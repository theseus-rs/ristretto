//! Compiler configuration and standard `javac` command-line argument parsing.

use crate::diagnostic::{ColorMode, Diagnostic, DiagnosticBag, ErrorFormat};
use crate::error::{Error, Result};
use crate::span::Span;
use crate::version::{SourceVersion, TargetVersion};
use crate::vfs::VirtualFileSystem;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Debug attribute emission controls (`-g`, `-g:none`, `-g:lines,vars,source`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DebugInfo {
    /// Emit `LineNumberTable`.
    pub lines: bool,
    /// Emit `LocalVariableTable` and `LocalVariableTypeTable`.
    pub vars: bool,
    /// Emit `SourceFile`.
    pub source: bool,
}

impl Default for DebugInfo {
    fn default() -> Self {
        // Matches OpenJDK `javac` default: lines + source, no local variable table unless `-g` or `-g:vars`.
        Self {
            lines: true,
            vars: false,
            source: true,
        }
    }
}

impl DebugInfo {
    /// Enable all debug information (`-g`).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            lines: true,
            vars: true,
            source: true,
        }
    }

    /// Disable all debug information (`-g:none`).
    #[must_use]
    pub const fn none() -> Self {
        Self {
            lines: false,
            vars: false,
            source: false,
        }
    }
}

/// Annotation processing execution mode (`-proc:none | only | full`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProcMode {
    /// Default mode (JDK 23+ disables implicit discovery unless `-processor` or `-proc:full` is specified).
    #[default]
    Default,
    /// Explicitly disable annotation processing (`-proc:none`).
    None,
    /// Run annotation processing only without compilation (`-proc:only`).
    Only,
    /// Enable full annotation processing discovery and compilation (`-proc:full`).
    Full,
}

/// Lint warning configuration (`-Xlint:...`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LintOptions {
    /// Enable all recommended lint warnings (`-Xlint` / `-Xlint:all`).
    pub all: bool,
    /// Disable all lint warnings (`-Xlint:none`).
    pub none: bool,
    /// Explicitly enabled lint categories.
    pub enabled: Vec<String>,
    /// Explicitly disabled lint categories (`-Xlint:-<cat>`).
    pub disabled: Vec<String>,
}

impl LintOptions {
    /// Named categories accepted by `OpenJDK` 25, including the synchronization alias.
    fn valid_category(category: &str) -> bool {
        matches!(
            category,
            "auxiliaryclass"
                | "cast"
                | "classfile"
                | "dangling-doc-comments"
                | "deprecation"
                | "dep-ann"
                | "divzero"
                | "empty"
                | "exports"
                | "fallthrough"
                | "finally"
                | "identity"
                | "synchronization"
                | "incubating"
                | "lossy-conversions"
                | "missing-explicit-ctor"
                | "module"
                | "opens"
                | "options"
                | "output-file-clash"
                | "overloads"
                | "overrides"
                | "path"
                | "processing"
                | "rawtypes"
                | "removal"
                | "requires-automatic"
                | "requires-transitive-automatic"
                | "serial"
                | "static"
                | "strictfp"
                | "text-blocks"
                | "this-escape"
                | "try"
                | "unchecked"
                | "varargs"
                | "preview"
                | "restricted"
                | "unused"
                | "null"
                | "constant-condition"
                | "resource-leak"
                | "ide"
        )
    }

    /// Return `true` if `category` is an extended IDE inspection category that is opt-in
    /// (never enabled implicitly by `-Xlint:all` to preserve `OpenJDK` `javac -Xlint:all -Werror`
    /// compatibility).
    #[must_use]
    pub fn is_ide_category(category: &str) -> bool {
        matches!(
            category,
            "unused" | "null" | "constant-condition" | "resource-leak" | "ide"
        )
    }

    /// Enable all extended Eclipse ECJ / `IntelliJ` IDE inspections (`unused`, `null`,
    /// `constant-condition`, `resource-leak`).
    pub fn enable_ide_inspections(&mut self) {
        self.none = false;
        self.disabled.retain(|c| !Self::is_ide_category(c));
        if !self.enabled.iter().any(|c| c == "ide") {
            self.enabled.push("ide".to_string());
        }
    }

    /// Return `true` if any extended IDE inspection category is active.
    #[must_use]
    pub fn any_ide_enabled(&self) -> bool {
        if self.none {
            return false;
        }
        self.is_enabled("unused")
            || self.is_enabled("null")
            || self.is_enabled("constant-condition")
            || self.is_enabled("resource-leak")
    }

    /// Return `true` if a specific lint category is active.
    #[must_use]
    pub fn is_enabled(&self, category: &str) -> bool {
        if self.none {
            return false;
        }
        if self.disabled.iter().any(|c| c == category) {
            return false;
        }
        if Self::is_ide_category(category) {
            if self.disabled.iter().any(|c| c == "ide")
                && !self.enabled.iter().any(|c| c == category)
            {
                return false;
            }
            return self.enabled.iter().any(|c| c == category || c == "ide");
        }
        self.all || self.enabled.iter().any(|c| c == category)
    }

    /// Return `true` if any lint warning category could possibly be active.
    #[must_use]
    pub fn any_enabled(&self) -> bool {
        !self.none && (self.all || !self.enabled.is_empty())
    }
}

/// Explicit module export override (`--add-exports <module>/<package>=<target>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddExport {
    /// Source module name.
    pub source_module: String,
    /// Exported package name (dot-separated).
    pub package: String,
    /// Target module name (or `ALL-UNNAMED`).
    pub target_module: String,
}

/// Complete configuration for a `ristretto_compiler` compilation or workspace session.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors standard javac CLI boolean flags cleanly"
)]
pub struct CompilerOptions {
    /// Target JDK home directory (auto-discovered if `None`).
    pub java_home: Option<PathBuf>,
    /// Disable automatic and configured system modules (the --system none option).
    pub no_system: bool,
    /// Historical `--release` target (sets source, target, and `ct.sym` API table simultaneously).
    pub release: Option<SourceVersion>,
    /// Source language level (`-source`).
    pub source_version: SourceVersion,
    /// Target bytecode level (`-target`).
    pub target_version: TargetVersion,
    /// Output directory for generated `.class` files (`-d`).
    pub output_dir: Option<PathBuf>,
    /// Class path entries (`-cp` / `-classpath`).
    pub class_path: Vec<PathBuf>,
    /// Whether an empty [`Self::class_path`] should default to the current working directory `.`
    /// (standard `javac` behavior when neither `CLASSPATH` nor `-cp` is supplied; set `false`
    /// when `-cp` is explicitly provided or for isolated in-memory/LSP compilations).
    pub use_default_class_path: bool,
    /// Source path entries (`-sourcepath` / `--source-path`).
    pub source_path: Vec<PathBuf>,
    /// An explicit empty source path disables implicit lookup on the class path.
    pub source_path_specified: bool,
    /// Whether classes discovered implicitly via `-sourcepath` should also have `.class` files
    /// written (`true` = `-implicit:class` default; `false` = `-implicit:none`).
    pub implicit_class_generation: bool,
    /// Prefer source files on `-sourcepath` over existing `.class` files (`-Xprefer:source`).
    pub prefer_source: bool,
    /// Module path entries (`-p` / `--module-path`).
    pub module_path: Vec<PathBuf>,
    /// Module source path entries (`--module-source-path`).
    pub module_source_path: Vec<PathBuf>,
    /// Version recorded in the generated module descriptor (`--module-version`).
    pub module_version: Option<String>,
    /// Patched modules (`--patch-module <module>=<paths>`).
    pub patch_modules: BTreeMap<String, Vec<PathBuf>>,
    /// Extra exports (`--add-exports`).
    pub add_exports: Vec<AddExport>,
    /// Extra root modules (`--add-modules`).
    pub add_modules: Vec<String>,
    /// Module limit set (`--limit-modules`).
    pub limit_modules: Vec<String>,
    /// Boot class path override (`-bootclasspath` / `--system`).
    pub boot_class_path: Vec<PathBuf>,
    /// Debug attribute controls (`-g`).
    pub debug_info: DebugInfo,
    /// Emit `MethodParameters` attribute (`-parameters`).
    pub parameters: bool,
    /// Source file character encoding (`-encoding`, default UTF-8).
    pub encoding: String,
    /// Emit deprecation details (`-deprecation`).
    pub deprecation: bool,
    /// Suppress all warnings (`-nowarn`).
    pub nowarn: bool,
    /// Treat warnings as errors (`-Werror`).
    pub warnings_as_errors: bool,
    /// Lint configuration (`-Xlint`).
    pub lint: LintOptions,
    /// Annotation processing mode (`-proc:...`).
    pub proc_mode: ProcMode,
    /// Explicit annotation processor class names (`-processor`).
    pub processors: Vec<String>,
    /// Annotation processor path (`-processorpath`).
    pub processor_path: Vec<PathBuf>,
    /// Destination for redirected classic diagnostics (-Xstdout).
    pub diagnostic_file: Option<PathBuf>,
    /// Modules supplying annotation processors.
    pub processor_module_path: Vec<PathBuf>,
    /// Java preview features require the `OpenJDK` backend.
    pub enable_preview: bool,
    /// Annotation processor options (`-Akey=value`).
    pub processor_options: Vec<String>,
    /// Generated source output directory (`-s`).
    pub source_output_dir: Option<PathBuf>,
    /// Native header output directory (`-h`).
    pub header_output_dir: Option<PathBuf>,
    /// Compiler plugins (`-Xplugin:...`).
    pub plugins: Vec<String>,
    /// Verbose logging (`-verbose`).
    pub verbose: bool,
    /// Diagnostic formatting style (`classic` vs `annotated`).
    pub error_format: ErrorFormat,
    /// ANSI color mode for diagnostics.
    pub color_mode: ColorMode,
    /// Maximum number of errors to report (`-Xmaxerrs`, default 100).
    pub max_errors: usize,
    /// Maximum number of warnings to report (`-Xmaxwarns`, default 100).
    pub max_warnings: usize,
    /// Input `.java` file paths parsed from CLI arguments.
    pub source_files: Vec<PathBuf>,
    /// Verify every emitted `.class` file with `ristretto_classfile::ClassFile::verify()`.
    pub verify_bytecode: bool,
    /// Number of worker threads (`0` = automatic via `rayon`).
    pub threads: usize,
    /// Print compiler version (`-version` / `--version` / `-fullversion` / `--full-version`).
    pub print_version: bool,
    /// Print CLI help (`-help` / `--help` / `-?`).
    pub print_help: bool,
    /// Print detailed explanation for a diagnostic code (`--explain Jxxxx`).
    pub explain_code: Option<String>,
}

impl Default for CompilerOptions {
    fn default() -> Self {
        Self {
            java_home: None,
            no_system: false,
            release: None,
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            output_dir: None,
            class_path: Vec::new(),
            use_default_class_path: true,
            source_path: Vec::new(),
            source_path_specified: false,
            implicit_class_generation: true,
            prefer_source: false,
            module_path: Vec::new(),
            module_source_path: Vec::new(),
            module_version: None,
            patch_modules: BTreeMap::new(),
            add_exports: Vec::new(),
            add_modules: Vec::new(),
            limit_modules: Vec::new(),
            boot_class_path: Vec::new(),
            debug_info: DebugInfo::default(),
            parameters: false,
            encoding: "UTF-8".to_string(),
            deprecation: false,
            nowarn: false,
            warnings_as_errors: false,
            lint: LintOptions::default(),
            proc_mode: ProcMode::Default,
            processors: Vec::new(),
            processor_path: Vec::new(),
            diagnostic_file: None,
            processor_module_path: Vec::new(),
            enable_preview: false,
            processor_options: Vec::new(),
            source_output_dir: None,
            header_output_dir: None,
            plugins: Vec::new(),
            verbose: false,
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Auto,
            max_errors: 100,
            max_warnings: 100,
            source_files: Vec::new(),
            verify_bytecode: false,
            threads: 0,
            print_version: false,
            print_help: false,
            explain_code: None,
        }
    }
}

impl CompilerOptions {
    // A configured java_home is the host that supplies ct.sym. An explicit
    // --system option, even with that same path, overrides platform selection.
    pub(crate) fn validate_release_platform(&self, explicit: Option<&str>) -> Result<()> {
        if self.release.is_some()
            && let Some(option) = explicit
                .or_else(|| self.no_system.then_some("--system"))
                .or_else(|| (!self.boot_class_path.is_empty()).then_some("-bootclasspath"))
        {
            return Err(Error::InvalidOption(format!(
                "option {option} cannot be used together with --release"
            )));
        }
        Ok(())
    }

    pub(crate) fn validate_module_paths(&self) -> Result<()> {
        if !self.module_source_path.is_empty()
            && (self.source_path_specified || !self.source_path.is_empty())
        {
            return Err(Error::InvalidOption(
                "cannot specify both --source-path and --module-source-path".into(),
            ));
        }
        let target = self
            .release
            .map_or_else(|| self.target_version.feature(), SourceVersion::feature);
        if target < 9
            && let Some((_, flag)) = [
                (!self.module_path.is_empty(), "--module-path"),
                (!self.module_source_path.is_empty(), "--module-source-path"),
                (self.module_version.is_some(), "--module-version"),
                (!self.patch_modules.is_empty(), "--patch-module"),
                (!self.add_exports.is_empty(), "--add-exports"),
                (!self.add_modules.is_empty(), "--add-modules"),
                (!self.limit_modules.is_empty(), "--limit-modules"),
            ]
            .into_iter()
            .find(|(present, _)| *present)
        {
            return Err(Error::InvalidOption(format!(
                "option {flag} not allowed with target {target}"
            )));
        }
        Ok(())
    }

    pub(crate) fn check_path_lint(
        &self,
        vfs: &dyn VirtualFileSystem,
        diagnostics: &mut DiagnosticBag,
    ) {
        if self.nowarn || !self.lint.is_enabled("path") {
            return;
        }
        let mut check_one = |path: &Path, allow_wildcard: bool| {
            // A class path or processor path wildcard denotes the JARs in the parent directory.
            if allow_wildcard
                && path.file_name().is_some_and(|name| name == "*")
                && path
                    .parent()
                    .is_some_and(|dir| dir.as_os_str().is_empty() || vfs.is_dir(dir))
            {
                return;
            }
            if !vfs.is_file(path) && !vfs.is_dir(path) {
                diagnostics.push(Diagnostic::warning(
                    Some("path"),
                    Span::SYNTHETIC,
                    format!(
                        "bad path element \"{}\": no such file or directory",
                        path.display()
                    ),
                ));
            }
        };
        for path in &self.class_path {
            check_one(path, true);
        }
        for path in &self.source_path {
            check_one(path, false);
        }
        for path in self
            .boot_class_path
            .iter()
            .filter(|p| !p.as_os_str().is_empty())
        {
            check_one(path, false);
        }
        for path in &self.module_path {
            check_one(path, false);
        }
        for path in self.patch_modules.values().flatten() {
            check_one(path, false);
        }
        for path in &self.processor_path {
            check_one(path, true);
        }
        for path in &self.processor_module_path {
            check_one(path, false);
        }
    }

    pub(crate) fn apply_release(&mut self) {
        if let Some(release) = self.release {
            self.source_version = release;
            self.target_version = release.default_target();
        }
    }

    /// Return `true` if this invocation requests Java annotation processors or compiler plugins
    /// that require a JVM host or fallback backend.
    #[must_use]
    pub fn requires_jvm_plugins_or_processors(&self) -> bool {
        if !self.plugins.is_empty() {
            return true;
        }
        if self.proc_mode == ProcMode::None {
            return false;
        }
        !self.processors.is_empty()
            || matches!(self.proc_mode, ProcMode::Only | ProcMode::Full)
            || !self.processor_path.is_empty()
            || !self.processor_module_path.is_empty()
    }

    /// Return `true` if any file-output options forbidden in memory-only mode are set (`-d`, `-s`, `-h`, `-Xstdout`).
    #[must_use]
    pub fn has_file_output_options(&self) -> bool {
        self.output_dir.is_some()
            || self.source_output_dir.is_some()
            || self.header_output_dir.is_some()
            || self.diagnostic_file.is_some()
    }

    /// Parse standard `javac` CLI arguments (including `@argfile` expansion).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] or [`Error::Io`] if any flag or `@argfile` is invalid.
    pub fn parse_javac_args<S: AsRef<OsStr>>(args: &[S]) -> Result<Self> {
        Self::parse_javac_args_with_defaults(Self::default(), args)
    }

    /// Parse standard `javac` CLI arguments starting from a pre-populated base [`CompilerOptions`]
    /// (preserving `java_home`, default `source_version`/`target_version`, `error_format`, and
    /// `color_mode` unless overridden in `args`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] or [`Error::Io`] if any flag or `@argfile` is invalid.
    pub fn parse_javac_args_with_defaults<S: AsRef<OsStr>>(
        mut opts: Self,
        args: &[S],
    ) -> Result<Self> {
        opts.apply_javac_args(args)?;
        Ok(opts)
    }

    /// Apply arguments using the initial source version as the selected JDK.
    /// Returns the option warnings for [`crate::Compiler::with_option_diagnostics`].
    ///
    /// # Errors
    ///
    /// On invalid arguments or an unreadable argument file, returns the parsing error.
    /// Earlier options such as `-Xstdout` remain available for reporting that error.
    pub fn apply_javac_args<S: AsRef<OsStr>>(&mut self, args: &[S]) -> Result<Vec<Diagnostic>> {
        self.apply_javac_args_in(args, Path::new(""))
    }

    /// Apply arguments relative to a compiler's working directory, including argument files,
    /// search paths and output locations. An empty directory preserves relative paths.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::apply_javac_args`].
    #[expect(
        clippy::too_many_lines,
        reason = "standard javac option table is clearest as a single structured dispatch"
    )]
    pub fn apply_javac_args_in<S: AsRef<OsStr>>(
        &mut self,
        args: &[S],
        directory: &Path,
    ) -> Result<Vec<Diagnostic>> {
        let opts = self;
        let jdk = opts.source_version.feature();
        let mut default_lints = !opts.lint.none;
        let expanded = expand_arg_files(args, directory)?;
        let mut has_source = false;
        let mut has_target = false;
        let mut system_override = false;
        let mut legacy_platform = None;
        let mut extensions = None;
        let mut endorsed = None;
        let mut empty_boot = false;
        let mut i = 0usize;

        while i < expanded.len() {
            let Some(raw_os) = expanded.get(i) else {
                break;
            };
            let raw_arg = raw_os.to_string_lossy();
            let (arg, inline_value) = match raw_arg.split_once('=') {
                Some((
                    flag @ ("--source"
                    | "--target"
                    | "--system"
                    | "--boot-class-path"
                    | "--processor-module-path"
                    | "--module-version"
                    | "--module-source-path"
                    | "--processor-path"),
                    value,
                )) => (flag, Some(value)),
                _ => (raw_arg.as_ref(), None),
            };
            let next_val = |idx: &mut usize, flag: &str| -> Result<String> {
                if let Some(value) = inline_value {
                    return Ok(value.to_string());
                }
                *idx += 1;
                expanded
                    .get(*idx)
                    .map(|v| v.to_string_lossy().into_owned())
                    .ok_or_else(|| Error::InvalidOption(format!("{flag} requires an argument")))
            };

            match arg {
                "-d" => {
                    opts.output_dir = Some(PathBuf::from(next_val(&mut i, "-d")?));
                }
                "-s" => {
                    opts.source_output_dir = Some(PathBuf::from(next_val(&mut i, "-s")?));
                }
                "-h" => {
                    opts.header_output_dir = Some(PathBuf::from(next_val(&mut i, "-h")?));
                }
                "-cp" | "-classpath" | "--class-path" => {
                    let val = next_val(&mut i, arg)?;
                    opts.class_path = split_class_path_list(&val);
                    opts.use_default_class_path = false;
                }
                "-sourcepath" | "--source-path" => {
                    let val = next_val(&mut i, arg)?;
                    opts.source_path_specified = true;
                    opts.source_path = split_path_list(&val);
                }
                "-p" | "--module-path" => {
                    let val = next_val(&mut i, arg)?;
                    opts.module_path = split_path_list(&val);
                }
                "--module-source-path" => {
                    let val = next_val(&mut i, arg)?;
                    if let Some((module, paths)) = module_mapping(&val) {
                        for path in split_path_list(paths) {
                            opts.module_source_path
                                .push(format!("{module}={}", path.display()).into());
                        }
                    } else {
                        opts.module_source_path.extend(split_path_list(&val));
                    }
                }
                "--module-version" => {
                    let version = next_val(&mut i, arg)?;
                    // ModuleDescriptor.Version requires a number first and
                    // nonempty components after the pre-release/build separators.
                    if !version.as_bytes().first().is_some_and(u8::is_ascii_digit)
                        || version.split_once(['-', '+']).is_some_and(|(_, rest)| {
                            rest.is_empty()
                                || rest
                                    .split_once('+')
                                    .is_some_and(|(_, build)| build.is_empty())
                        })
                    {
                        return Err(Error::InvalidOption(format!(
                            "bad value for --module-version option: '{version}'"
                        )));
                    }
                    opts.module_version = Some(version);
                }
                "--patch-module" => {
                    let val = next_val(&mut i, "--patch-module")?;
                    parse_patch_module(&val, &mut opts.patch_modules)?;
                }
                "--add-exports" => {
                    let val = next_val(&mut i, "--add-exports")?;
                    opts.add_exports.push(parse_add_export(&val)?);
                }
                "--add-modules" => {
                    let val = next_val(&mut i, "--add-modules")?;
                    opts.add_modules
                        .extend(val.split(',').filter(|s| !s.is_empty()).map(str::to_string));
                }
                "--limit-modules" => {
                    let val = next_val(&mut i, "--limit-modules")?;
                    opts.limit_modules
                        .extend(val.split(',').filter(|s| !s.is_empty()).map(str::to_string));
                }
                "--system" => {
                    system_override = true;
                    let val = next_val(&mut i, arg)?;
                    opts.no_system = val == "none";
                    opts.java_home = (!opts.no_system).then(|| directory.join(&val));
                    if let Some(home) = &opts.java_home
                        && !home.join("lib/modules").is_file()
                    {
                        return Err(Error::InvalidOption(format!("invalid system image: {val}")));
                    }
                }
                "-bootclasspath" | "--boot-class-path" => {
                    legacy_platform = Some(arg.to_owned());
                    let val = next_val(&mut i, arg)?;
                    opts.boot_class_path = split_path_list(&val);
                    empty_boot = opts.boot_class_path.is_empty();
                }
                "--release" => {
                    let val = next_val(&mut i, "--release")?;
                    let ver = SourceVersion::from_str(&val)?;
                    opts.release = Some(ver);
                    opts.source_version = ver;
                    opts.target_version = ver.default_target();
                }
                "-source" | "--source" => {
                    let val = next_val(&mut i, arg)?;
                    opts.source_version = SourceVersion::from_str(&val)?;
                    has_source = true;
                }
                "-target" | "--target" => {
                    let val = next_val(&mut i, arg)?;
                    opts.target_version = TargetVersion::from_str(&val)?;
                    has_target = true;
                }
                "-encoding" => {
                    opts.encoding = next_val(&mut i, "-encoding")?;
                }
                "-g" => {
                    opts.debug_info = DebugInfo::all();
                }
                "-g:none" => {
                    opts.debug_info = DebugInfo::none();
                }
                "-parameters" => {
                    opts.parameters = true;
                }
                "-deprecation" => {
                    opts.deprecation = true;
                }
                "-nowarn" => {
                    opts.nowarn = true;
                }
                "-Werror" => {
                    opts.warnings_as_errors = true;
                }
                "-verbose" => {
                    opts.verbose = true;
                }
                "-version" | "--version" | "-fullversion" | "--full-version" => {
                    opts.print_version = true;
                }
                "-help" | "--help" | "-?" => {
                    opts.print_help = true;
                }
                "-Xlint" => {
                    default_lints = true;
                    opts.lint.none = false;
                    opts.lint.all = true;
                }
                "-processor" => {
                    let val = next_val(&mut i, "-processor")?;
                    opts.processors
                        .extend(val.split(',').filter(|s| !s.is_empty()).map(str::to_string));
                }
                "--processor-module-path" => {
                    opts.processor_module_path = split_path_list(&next_val(&mut i, arg)?);
                }
                "--enable-preview" => opts.enable_preview = true,
                "-processorpath" | "--processor-path" => {
                    let val = next_val(&mut i, arg)?;
                    opts.processor_path = split_path_list(&val);
                }
                "-Xmaxerrs" => {
                    let val = next_val(&mut i, "-Xmaxerrs")?;
                    opts.max_errors = val
                        .parse()
                        .map_err(|_| Error::InvalidOption(format!("invalid -Xmaxerrs: {val}")))?;
                }
                "-Xmaxwarns" => {
                    let val = next_val(&mut i, "-Xmaxwarns")?;
                    opts.max_warnings = val
                        .parse()
                        .map_err(|_| Error::InvalidOption(format!("invalid -Xmaxwarns: {val}")))?;
                }
                "-implicit:none" => {
                    opts.implicit_class_generation = false;
                }
                "-implicit:class" => {
                    opts.implicit_class_generation = true;
                }
                "-Xprefer:source" => {
                    opts.prefer_source = true;
                }
                "-Xprefer:newer" => {
                    opts.prefer_source = false;
                }
                "-Xstdout" => opts.diagnostic_file = Some(directory.join(next_val(&mut i, arg)?)),
                "-extdirs" | "-endorseddirs" => {
                    legacy_platform = Some(arg.to_owned());
                    let dirs = split_path_list(&next_val(&mut i, arg)?);
                    let paths = dirs
                        .into_iter()
                        .map(|p| directory.join(p))
                        .collect::<Vec<_>>();
                    if arg == "-extdirs" {
                        extensions = Some(paths);
                    } else {
                        endorsed = Some(paths);
                    }
                }
                "-Xdiags:compact"
                | "-Xdiags:verbose"
                | "-XDignore.symbol.file"
                | "-Xdoclint:none" => {
                    // Recognized compatibility flags.
                }
                s if s.starts_with("-g:") => {
                    let rest = s.strip_prefix("-g:").unwrap_or("");
                    if rest == "none" {
                        opts.debug_info = DebugInfo::none();
                    } else {
                        let mut info = DebugInfo::none();
                        for part in rest.split(',') {
                            match part {
                                "lines" => info.lines = true,
                                "vars" => info.vars = true,
                                "source" => info.source = true,
                                other => {
                                    return Err(Error::InvalidOption(format!(
                                        "invalid -g option: {other}"
                                    )));
                                }
                            }
                        }
                        opts.debug_info = info;
                    }
                }
                s if s.starts_with("-Xlint:") => {
                    let rest = s.strip_prefix("-Xlint:").unwrap_or("");
                    for part in rest.split(',') {
                        match part {
                            "all" => {
                                default_lints = true;
                                opts.lint.none = false;
                                opts.lint.all = true;
                                opts.lint.disabled.clear();
                            }
                            "none" => {
                                default_lints = false;
                                opts.lint.none = true;
                                opts.lint.all = false;
                                opts.lint.enabled.clear();
                            }
                            "" if !rest.is_empty() => {}
                            neg if let Some(cat) = neg.strip_prefix('-')
                                && LintOptions::valid_category(cat) =>
                            {
                                opts.lint.enabled.retain(|c| c != cat);
                                if !opts.lint.disabled.iter().any(|c| c == cat) {
                                    opts.lint.disabled.push(cat.to_string());
                                }
                            }
                            pos if LintOptions::valid_category(pos) => {
                                opts.lint.none = false;
                                opts.lint.disabled.retain(|c| c != pos);
                                if !opts.lint.enabled.iter().any(|c| c == pos) {
                                    opts.lint.enabled.push(pos.to_string());
                                }
                            }
                            _ => return Err(Error::InvalidOption(format!("invalid flag: {s}"))),
                        }
                    }
                }
                s if s.starts_with("-proc:") => match s.strip_prefix("-proc:").unwrap_or("") {
                    "none" => opts.proc_mode = ProcMode::None,
                    "only" => opts.proc_mode = ProcMode::Only,
                    "full" => opts.proc_mode = ProcMode::Full,
                    other => {
                        return Err(Error::InvalidOption(format!(
                            "invalid -proc option: {other}"
                        )));
                    }
                },
                s if let Some(option) = s.strip_prefix("-A") => {
                    let key = option.split_once('=').map_or(option, |(key, _)| key);
                    if !key.split('.').all(processor_key_identifier) {
                        return Err(Error::InvalidOption(format!(
                            "key in annotation processor option '{s}' is not a dot-separated sequence of identifiers"
                        )));
                    }
                    opts.processor_options.push(option.to_string());
                }
                s if s.starts_with("-Xplugin:") => {
                    opts.plugins
                        .push(s.strip_prefix("-Xplugin:").unwrap_or("").to_string());
                }
                s if s.starts_with("-J") || s.starts_with("-XD") => {
                    // JVM pass-through / internal diagnostics flags accepted silently.
                }
                s if s.starts_with("--class-path=") => {
                    let val = s.strip_prefix("--class-path=").unwrap_or("");
                    opts.class_path = split_class_path_list(val);
                    opts.use_default_class_path = false;
                }
                s if s.starts_with("--source-path=") => {
                    let val = s.strip_prefix("--source-path=").unwrap_or("");
                    opts.source_path_specified = true;
                    opts.source_path = split_path_list(val);
                }
                s if s.starts_with("--module-path=") => {
                    let val = s.strip_prefix("--module-path=").unwrap_or("");
                    opts.module_path = split_path_list(val);
                }
                s if s.starts_with("--patch-module=") => {
                    let val = s.strip_prefix("--patch-module=").unwrap_or("");
                    parse_patch_module(val, &mut opts.patch_modules)?;
                }
                s if s.starts_with("--add-modules=") || s.starts_with("--limit-modules=") => {
                    if let Some((flag, value)) = s.split_once('=') {
                        let names = if flag == "--add-modules" {
                            &mut opts.add_modules
                        } else {
                            &mut opts.limit_modules
                        };
                        names.extend(
                            value
                                .split(',')
                                .filter(|v| !v.is_empty())
                                .map(str::to_string),
                        );
                    }
                }
                s if s.starts_with("--add-exports=") => {
                    let val = s.strip_prefix("--add-exports=").unwrap_or("");
                    opts.add_exports.push(parse_add_export(val)?);
                }
                s if s.starts_with("--release=") => {
                    let val = s.strip_prefix("--release=").unwrap_or("");
                    let ver = SourceVersion::from_str(val)?;
                    opts.release = Some(ver);
                    opts.source_version = ver;
                    opts.target_version = ver.default_target();
                }
                "--error-format" => {
                    let val = next_val(&mut i, "--error-format")?;
                    opts.error_format =
                        ErrorFormat::from_str(&val).map_err(Error::InvalidOption)?;
                }
                s if s.starts_with("--error-format=") => {
                    let val = s.strip_prefix("--error-format=").unwrap_or("");
                    opts.error_format = ErrorFormat::from_str(val).map_err(Error::InvalidOption)?;
                }
                "--color" => {
                    let val = next_val(&mut i, "--color")?;
                    opts.color_mode = ColorMode::from_str(&val).map_err(Error::InvalidOption)?;
                }
                s if s.starts_with("--color=") => {
                    let val = s.strip_prefix("--color=").unwrap_or("");
                    opts.color_mode = ColorMode::from_str(val).map_err(Error::InvalidOption)?;
                }
                "--explain" => {
                    let val = next_val(&mut i, "--explain")?;
                    opts.explain_code = Some(val);
                }
                s if s.starts_with("--explain=") => {
                    let val = s.strip_prefix("--explain=").unwrap_or("");
                    opts.explain_code = Some(val.to_string());
                }
                s if s.is_empty() || s.starts_with('-') => {
                    return Err(Error::InvalidOption(format!("invalid flag: {s}")));
                }
                _ => {
                    opts.source_files.push(PathBuf::from(raw_os));
                }
            }
            i += 1;
        }

        if !directory.as_os_str().is_empty() {
            opts.resolve_paths(directory);
        }
        // An explicit empty search path removes the default platform. Keep
        // it distinct from an unspecified override, even with a user.dir.
        if empty_boot {
            opts.boot_class_path.push(PathBuf::new());
        }
        opts.validate_release_platform(
            legacy_platform
                .as_deref()
                .or_else(|| system_override.then_some("--system")),
        )?;
        if opts.release.is_some() && (has_source || has_target) {
            return Err(Error::InvalidOption(
                "option --release cannot be used together with -source or -target".to_string(),
            ));
        }
        // Preserve the configured default target when only `-source` is passed (matching OpenJDK
        // `javac`: `-source 8` on JDK 25 emits classfile major 69 unless `-target` or `--release`
        // is also given), bumping target only if the default target is lower than `-source`.
        if has_source
            && !has_target
            && opts.target_version.feature() < opts.source_version.feature()
        {
            opts.target_version = opts.source_version.default_target();
        }
        if opts.target_version.feature() < opts.source_version.feature() {
            return Err(Error::InvalidOption(format!(
                "source release {} requires target release {} or higher",
                opts.source_version, opts.source_version
            )));
        }

        // Leave final platform checks to the host for JVM-only invocations.
        // A programmatically supplied boot index remains usable at any level.
        if !opts.enable_preview && !opts.requires_jvm_plugins_or_processors() {
            opts.validate_module_paths()?;
            let target = opts.target_version.feature();
            let incompatible = if target < 9 {
                system_override.then_some("--system")
            } else {
                legacy_platform.as_deref()
            };
            if let Some(flag) = incompatible {
                return Err(Error::InvalidOption(format!(
                    "option {flag} not allowed with target {target}"
                )));
            }
        }
        // Unlike most lint categories, options is enabled by default. Keep
        // -Xlint:none,unchecked distinct from -Xlint:unchecked.
        let warnings = if opts.nowarn
            || !(opts.lint.is_enabled("options")
                || (default_lints && !opts.lint.disabled.iter().any(|s| s == "options")))
        {
            Vec::new()
        } else {
            opts.version_warnings(jdk, system_override)
        };
        if extensions.is_some() || endorsed.is_some() {
            opts.legacy_search_path(
                extensions.as_deref(),
                endorsed.as_deref().unwrap_or_default(),
            );
        }
        Ok(warnings)
    }

    // Keep the existing public options layout. Materialize javac's ordered
    // platform path once, after all overrides and path resolution.
    fn legacy_search_path(&mut self, extensions: Option<&[PathBuf]>, endorsed: &[PathBuf]) {
        let mut path = directory_archives(endorsed);
        if self.boot_class_path.is_empty() {
            if let Some(home) = self
                .java_home
                .clone()
                .or_else(crate::classpath::discover_default_java_home)
            {
                let image = home.join("lib/modules");
                if image.is_file() {
                    path.push(image);
                } else {
                    path.extend(legacy_jdk_archives(&home, extensions.is_none()));
                }
            }
        } else {
            path.append(&mut self.boot_class_path);
        }
        if let Some(dirs) = extensions {
            path.extend(directory_archives(dirs));
        }
        self.boot_class_path = path;
    }

    fn resolve_paths(&mut self, directory: &Path) {
        if self.use_default_class_path && self.class_path.is_empty() {
            self.class_path.push(PathBuf::from("."));
            self.use_default_class_path = false;
        }
        for path in self
            .source_files
            .iter_mut()
            .chain(&mut self.output_dir)
            .chain(&mut self.header_output_dir)
            .chain(&mut self.source_output_dir)
            .chain(&mut self.class_path)
            .chain(&mut self.source_path)
            .chain(&mut self.module_path)
            .chain(
                self.boot_class_path
                    .iter_mut()
                    .filter(|p| !p.as_os_str().is_empty()),
            )
            .chain(&mut self.processor_path)
            .chain(&mut self.processor_module_path)
            .chain(self.patch_modules.values_mut().flatten())
        {
            if path.is_relative() {
                *path = directory.join(&*path);
            }
        }
        for path in &mut self.module_source_path {
            if let Some((module, root)) = path.to_str().and_then(module_mapping) {
                *path = format!("{module}={}", directory.join(root).display()).into();
            } else if path.is_relative() {
                *path = directory.join(&*path);
            }
        }
    }

    fn version_warnings(&self, jdk: u16, system_override: bool) -> Vec<Diagnostic> {
        let mut warnings = Vec::new();
        let mut warn = |message| {
            warnings.push(Diagnostic::warning(
                Some("options"),
                Span::SYNTHETIC,
                message,
            ));
        };
        let source = self.source_version.feature();
        let target = self.target_version.feature();
        if self.release.is_none() && source < jdk {
            let bootstrap = source < 9 || jdk <= 11;
            let missing = if bootstrap {
                self.boot_class_path.is_empty()
            } else {
                !system_override
            };
            if missing {
                let path = match (bootstrap, jdk >= 25) {
                    (true, false) => "bootstrap class path not set",
                    (true, true) => "bootstrap class path is not set",
                    (false, false) => "system modules path not set",
                    (false, true) => "location of system modules is not set",
                };
                warn(format!("{path} in conjunction with -source {source}"));
            }
        }
        // javac warns for the oldest supported level, including --release.
        let obsolete = match jdk {
            20.. => 8,
            12.. => 7,
            9.. => 6,
            8 => 5,
            _ => return warnings,
        };
        for (name, level) in [("source", source), ("target", target)] {
            if level == obsolete {
                warn(format!(
                    "{name} value {level} is obsolete and will be removed in a future release"
                ));
            }
        }
        if source == obsolete || target == obsolete {
            warn("To suppress warnings about obsolete options, use -Xlint:-options.".into());
        }
        warnings
    }
}

// Processor keys allow keywords, but no source escapes, whitespace or comments.
fn processor_key_identifier(part: &str) -> bool {
    use crate::lexer::{TokenKind, lex};
    use crate::span::FileId;
    if part.is_empty() || part.contains('\\') {
        return false;
    }
    let tokens = lex(
        FileId::SYNTHETIC,
        part,
        SourceVersion::Java25,
        &mut DiagnosticBag::new(),
    );
    tokens.tokens.first().is_some_and(|token| {
        (token.kind == TokenKind::Ident || token.kind.is_keyword())
            && tokens.text(*token, part) == part
    })
}

// Retain the module qualifier in the public path list, including when a
// module is assembled from several separate source roots.
pub(crate) fn module_mapping(value: &str) -> Option<(&str, &str)> {
    let (module, paths) = value.split_once('=')?;
    (!module.is_empty() && !module.contains(['/', '\\', ':'])).then_some((module, paths))
}

pub(crate) fn legacy_jdk_archives(home: &Path, include_extensions: bool) -> Vec<PathBuf> {
    let mut jars: Vec<_> = [
        "jre/lib/rt.jar",
        "jre/lib/jce.jar",
        "jre/lib/jfr.jar",
        "jre/lib/jsse.jar",
        "jre/lib/charsets.jar",
        "lib/rt.jar",
        "lib/jfr.jar",
    ]
    .into_iter()
    .map(|rel| home.join(rel))
    .filter(|p| p.is_file())
    .collect();
    if include_extensions {
        jars.extend(directory_archives(&[home.join("jre/lib/ext")]));
    }
    jars
}

fn directory_archives(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut archives = Vec::new();
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let start = archives.len();
            archives.extend(entries.flatten().map(|entry| entry.path()).filter(|p| {
                p.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("zip")
                }) && p.is_file()
            }));
            if let Some(added) = archives.get_mut(start..) {
                added.sort();
            }
        }
    }
    archives
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    #[cfg(target_family = "wasm")]
    {
        value
            .split(':')
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::split_paths(value)
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    }
}

fn split_class_path_list(value: &str) -> Vec<PathBuf> {
    #[cfg(target_family = "wasm")]
    {
        value
            .split(':')
            .map(|p| {
                if p.is_empty() {
                    PathBuf::from(".")
                } else {
                    PathBuf::from(p)
                }
            })
            .collect()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::split_paths(value)
            .map(|p| {
                if p.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    p
                }
            })
            .collect()
    }
}

fn parse_patch_module(value: &str, out: &mut BTreeMap<String, Vec<PathBuf>>) -> Result<()> {
    let Some((module, paths)) = value.split_once('=') else {
        return Err(Error::InvalidOption(format!(
            "invalid --patch-module value: {value}"
        )));
    };
    if module.is_empty() {
        return Err(Error::InvalidOption(format!(
            "missing module name in --patch-module: {value}"
        )));
    }
    out.entry(module.to_string())
        .or_default()
        .extend(split_path_list(paths));
    Ok(())
}

fn parse_add_export(value: &str) -> Result<AddExport> {
    let Some((lhs, target)) = value.split_once('=') else {
        return Err(Error::InvalidOption(format!(
            "invalid --add-exports value: {value}"
        )));
    };
    let Some((source_module, package)) = lhs.split_once('/') else {
        return Err(Error::InvalidOption(format!(
            "invalid --add-exports module/package: {value}"
        )));
    };
    if source_module.is_empty()
        || package.is_empty()
        || target.is_empty()
        || target.split(',').any(str::is_empty)
    {
        return Err(Error::InvalidOption(format!(
            "invalid --add-exports value: {value}"
        )));
    }
    Ok(AddExport {
        source_module: source_module.to_string(),
        package: package.to_string(),
        target_module: target.to_string(),
    })
}

/// Expand `@argfile` command-line arguments recursively according to `javac` quoting rules.
fn expand_arg_files<S: AsRef<OsStr>>(args: &[S], directory: &Path) -> Result<Vec<OsString>> {
    let mut visited = std::collections::BTreeSet::new();
    let mut result = Vec::with_capacity(args.len());
    expand_arg_files_inner(args, directory, 0, &mut visited, &mut result)?;
    Ok(result)
}

fn expand_arg_files_inner<S: AsRef<OsStr>>(
    args: &[S],
    directory: &Path,
    depth: usize,
    active: &mut std::collections::BTreeSet<PathBuf>,
    result: &mut Vec<OsString>,
) -> Result<()> {
    const MAX_ARGFILE_DEPTH: usize = 16;
    if depth > MAX_ARGFILE_DEPTH {
        return Err(Error::InvalidOption(
            "nested @argfile expansion exceeded maximum depth".to_string(),
        ));
    }
    for arg in args {
        let os = arg.as_ref();
        if let Some(text) = os.to_str()
            && let Some(path_str) = text.strip_prefix('@')
            && !path_str.is_empty()
        {
            let path = directory.join(path_str);
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !active.insert(canonical.clone()) {
                return Err(Error::InvalidOption(format!(
                    "cyclic @argfile reference: {}",
                    path.display()
                )));
            }
            let content =
                std::fs::read_to_string(&path).map_err(|err| Error::io(Some(path), err))?;
            let tokens: Vec<OsString> = tokenize_argfile(&content)?
                .into_iter()
                .map(OsString::from)
                .collect();
            let res = expand_arg_files_inner(&tokens, directory, depth + 1, active, result);
            active.remove(&canonical);
            res?;
            continue;
        }
        result.push(os.to_os_string());
    }
    Ok(())
}

/// Parse a `javac` `@argfile` supporting `#` comments, single/double quotes, and backslash escapes.
fn tokenize_argfile(content: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    match next {
                        '\r' | '\n' => {
                            // A quoted continuation consumes the single line terminator and any
                            // horizontal leading indentation on the next line, preserving any
                            // subsequent blank lines.
                            if next == '\r' {
                                let _ = chars.next_if_eq(&'\n');
                            }
                            while chars
                                .next_if(|c| matches!(*c, ' ' | '\t' | '\x0c'))
                                .is_some()
                            {}
                        }
                        'n' => current.push('\n'),
                        'r' => current.push('\r'),
                        't' => current.push('\t'),
                        other => current.push(other),
                    }
                }
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            '#' if !in_token => {
                for c in chars.by_ref() {
                    if matches!(c, '\n' | '\r') {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err(Error::InvalidOption(
            "unclosed quote in @argfile".to_string(),
        ));
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_javac_args() {
        let opts = CompilerOptions::parse_javac_args(&[
            "--release",
            "17",
            "-g",
            "-parameters",
            "-Xlint:unchecked,-deprecation",
            "-d",
            "out",
            "--error-format=annotated",
            "Main.java",
        ])
        .expect("parse");
        assert_eq!(opts.release, Some(SourceVersion::Java17));
        assert_eq!(opts.source_version, SourceVersion::Java17);
        assert_eq!(opts.target_version, TargetVersion(SourceVersion::Java17));
        assert_eq!(opts.debug_info, DebugInfo::all());
        assert!(opts.parameters);
        assert!(opts.lint.is_enabled("unchecked"));
        assert!(!opts.lint.is_enabled("deprecation"));
        assert_eq!(opts.error_format, ErrorFormat::Annotated);
        assert_eq!(opts.source_files, vec![PathBuf::from("Main.java")]);
    }

    #[test]
    fn test_tokenize_argfile() {
        let tokens = tokenize_argfile("# comment\n-d \"out dir\"\nA.java\nB.java\n").expect("tok");
        assert_eq!(tokens, vec!["-d", "out dir", "A.java", "B.java"]);
        let escaped = tokenize_argfile("-d \"a\\tb\" 'c\\nd' tail").expect("tok");
        assert_eq!(escaped, vec!["-d", "a\tb", "c\nd", "tail"]);

        // Quoted backslash-newline preserves subsequent blank lines.
        assert_eq!(
            tokenize_argfile("\"hello\\\n   world\"").expect("cont"),
            vec!["helloworld"]
        );
        assert_eq!(
            tokenize_argfile("\"hello\\\n\nworld\"").expect("blank lf"),
            vec!["hello\nworld"]
        );
        assert_eq!(
            tokenize_argfile("\"hello\\\r\n\r\nworld\"").expect("blank crlf"),
            vec!["hello\r\nworld"]
        );
        // `#` comments terminate on `\r` as well as `\n`.
        assert_eq!(
            tokenize_argfile("# cr comment\r-g\rA.java").expect("cr comment"),
            vec!["-g", "A.java"]
        );
        // Unclosed quotes return `Error::InvalidOption`.
        assert!(matches!(
            tokenize_argfile("-d \"unclosed"),
            Err(Error::InvalidOption(_))
        ));
    }

    #[test]
    fn test_parse_additional_javac_flags_and_errors() {
        let opts = CompilerOptions::parse_javac_args(&[
            "--system=none",
            "-version",
            "-help",
            "-implicit:class",
            "-Xprefer:newer",
            "-Xlint:all,,deprecation,-unchecked",
            "--add-modules",
            "java.sql,java.xml",
            "--color",
            "always",
            "--error-format",
            "annotated",
            "--explain",
            "J0001",
            "-source",
            "17",
            "-cp",
            "",
        ])
        .expect("parse additional flags");
        assert!(opts.no_system);
        assert!(opts.print_version);
        assert!(opts.print_help);
        assert!(opts.implicit_class_generation);
        assert!(!opts.prefer_source);
        assert!(opts.lint.is_enabled("deprecation"));
        assert!(!opts.lint.is_enabled("unchecked"));
        assert_eq!(opts.add_modules, vec!["java.sql", "java.xml"]);
        assert_eq!(opts.color_mode, ColorMode::Always);
        assert_eq!(opts.error_format, ErrorFormat::Annotated);
        assert_eq!(opts.explain_code.as_deref(), Some("J0001"));
        assert_eq!(opts.source_version, SourceVersion::Java17);
        assert_eq!(opts.target_version, TargetVersion(SourceVersion::Java25));
        assert_eq!(opts.class_path, vec![PathBuf::from(".")]);

        let bumped = CompilerOptions::parse_javac_args_with_defaults(
            CompilerOptions {
                source_version: SourceVersion::Java11,
                target_version: TargetVersion(SourceVersion::Java11),
                ..CompilerOptions::default()
            },
            &["-source", "21"],
        )
        .expect("bump target");
        assert_eq!(bumped.target_version, TargetVersion(SourceVersion::Java21));

        let opts_classic =
            CompilerOptions::parse_javac_args(&["--error-format", "classic"]).expect("classic");
        assert_eq!(opts_classic.error_format, ErrorFormat::Classic);
        assert!(matches!(
            CompilerOptions::parse_javac_args(&["--error-format"]),
            Err(Error::InvalidOption(_))
        ));
        assert!(matches!(
            CompilerOptions::parse_javac_args(&["--error-format", "invalid"]),
            Err(Error::InvalidOption(_))
        ));

        let opts_eq = CompilerOptions::parse_javac_args(&["--explain=J0200"]).expect("explain=");
        assert_eq!(opts_eq.explain_code.as_deref(), Some("J0200"));

        assert!(CompilerOptions::parse_javac_args(&["-Xlint:not_a_real_lint"]).is_err());
    }
}
