//! Configuration types and fluent [`JlinkBuilder`] API for `ristretto_jlink`.

use crate::error::{Error, Result};
use crate::pattern::PatternList;
use crate::plugin::Plugin;
use indexmap::IndexMap;
use ristretto_jimage::{Compression, Endian};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Specification for a generated launcher command (`--launcher <name>=<module>[/<main-class>]`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LauncherSpec {
    /// Name of the launcher command written to `$OUTPUT/bin/<name>`.
    pub name: String,
    /// Target JPMS module name.
    pub module: String,
    /// Optional fully qualified main class name. When `None`, `jlink` reads `ModuleMainClass`
    /// from the target module's `module-info.class`.
    pub main_class: Option<String>,
}

impl LauncherSpec {
    /// Construct a new [`LauncherSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if `name` or `module` is empty or contains illegal path
    /// characters.
    pub fn new(
        name: impl Into<String>,
        module: impl Into<String>,
        main_class: Option<String>,
    ) -> Result<Self> {
        let name = name.into();
        let module = module.into();
        validate_launcher_name(&name)?;
        if module.is_empty() {
            return Err(Error::InvalidOption(
                "launcher module name cannot be empty".to_string(),
            ));
        }
        if let Some(mc) = &main_class
            && mc.is_empty()
        {
            return Err(Error::InvalidOption(
                "launcher main class cannot be empty".to_string(),
            ));
        }
        Ok(Self {
            name,
            module,
            main_class,
        })
    }

    /// Parse an `OpenJDK` `--launcher <name>=<module>[/<main-class>]` specification.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if `spec` does not follow `<name>=<module>[/<main-class>]`.
    pub fn parse(spec: &str) -> Result<Self> {
        let Some((name, target)) = spec.split_once('=') else {
            return Err(Error::InvalidOption(format!(
                "invalid --launcher argument (expected <name>=<module>[/<main-class>]): {spec}"
            )));
        };
        let (module, main_class) = match target.split_once('/') {
            Some((m, mc)) => (m, Some(mc.to_string())),
            None => (target, None),
        };
        Self::new(name, module, main_class)
    }
}

impl FromStr for LauncherSpec {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

fn validate_launcher_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return Err(Error::InvalidOption(format!(
            "invalid launcher name: {name}"
        )));
    }
    Ok(())
}

/// Parsed `--compress` configuration supporting `OpenJDK` `zip-[0-9]` and legacy `0`/`1`/`2`
/// values plus optional `:filter=<pattern-list>`.
#[derive(Clone, Debug)]
pub struct CompressionSpec {
    /// Mapped `JImage` compression strategy.
    pub compression: Compression,
    /// Optional resource filter restricting compression to matching entries.
    pub filter: Option<PatternList>,
    /// True if a deprecated legacy numeric level (`0`, `1`, `2`) was specified.
    pub legacy: bool,
    /// Original raw value string (for warnings or `--save-opts`).
    pub raw: String,
}

impl Default for CompressionSpec {
    fn default() -> Self {
        Self {
            compression: Compression::None,
            filter: None,
            legacy: false,
            raw: "zip-0".to_string(),
        }
    }
}

impl CompressionSpec {
    /// Parse an `OpenJDK` `--compress` argument (`zip-0`..`zip-9`, legacy `0`/`1`/`2`, with
    /// optional `:filter=<pattern-list>`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] or [`Error::InvalidPattern`] if the compression level or
    /// optional filter pattern is invalid.
    pub fn parse(spec: &str) -> Result<Self> {
        let (level_part, filter) = if let Some((lvl, rest)) = spec.split_once(':') {
            let Some(pat_str) = rest.strip_prefix("filter=") else {
                return Err(Error::InvalidOption(format!(
                    "invalid --compress argument: {spec}"
                )));
            };
            (lvl, Some(PatternList::parse(pat_str)?))
        } else {
            (spec, None)
        };

        let (compression, legacy) = match level_part {
            "zip-0" => (Compression::None, false),
            "0" => (Compression::None, true),
            "1" => (Compression::Zip(1), true),
            "2" => (Compression::ZIP_DEFAULT, true),
            other => {
                if let Some(digit) = other.strip_prefix("zip-")
                    && digit.len() == 1
                    && let Ok(lvl) = digit.parse::<u32>()
                    && lvl <= 9
                {
                    let c = if lvl == 0 {
                        Compression::None
                    } else {
                        Compression::Zip(lvl)
                    };
                    (c, false)
                } else {
                    return Err(Error::InvalidOption(format!(
                        "invalid compression level: {spec} (expected zip-[0-9] or 0|1|2)"
                    )));
                }
            }
        };

        Ok(Self {
            compression,
            filter,
            legacy,
            raw: spec.to_string(),
        })
    }
}

/// Parse an `--endian` argument (`little` or `big`).
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] for any value other than `little` or `big`.
pub fn parse_endian(value: &str) -> Result<Endian> {
    match value {
        "little" => Ok(Endian::Little),
        "big" => Ok(Endian::Big),
        _ => Err(Error::InvalidOption(format!(
            "invalid endian value: {value} (expected 'little' or 'big')"
        ))),
    }
}

/// Built-in plugin toggle and filter configuration carried inside [`JlinkOptions`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors distinct independent OpenJDK jlink boolean plugin flags"
)]
#[derive(Clone, Debug, Default)]
pub struct PluginOptions {
    /// Strip Java debug attributes (`--strip-debug` / `--strip-java-debug-attributes`).
    pub strip_debug: bool,
    /// Optional `JImage` compression configuration (`--compress`).
    pub compression: Option<CompressionSpec>,
    /// Exclude C/C++ `include/` header files (`--no-header-files` / `--exclude-jmod-section=headers`).
    pub no_header_files: bool,
    /// Exclude `man/` pages (`--no-man-pages` / `--exclude-jmod-section=man`).
    pub no_man_pages: bool,
    /// Exclude `bin/` native commands from JMODs (`--strip-native-commands`).
    pub strip_native_commands: bool,
    /// Image file exclusion patterns (`--exclude-files`).
    pub exclude_files: PatternList,
    /// `JImage` resource exclusion patterns (`--exclude-resources`).
    pub exclude_resources: PatternList,
    /// BCP-47 language tags to retain in `jdk.localedata` (`--include-locales`).
    pub include_locales: Vec<String>,
    /// Extra VM options to embed via `--add-options`.
    pub add_options: Vec<String>,
    /// Override `java.vendor.version` (`--vendor-version`).
    pub vendor_version: Option<String>,
    /// Override `java.vendor.url.bug` (`--vendor-bug-url`).
    pub vendor_bug_url: Option<String>,
    /// Override VM crash bug URL (`--vendor-vm-bug-url`).
    pub vendor_vm_bug_url: Option<String>,
    /// Deduplicate identical legal notices across modules (`--dedup-legal-notices`).
    pub dedup_legal_notices: bool,
    /// Fail deduplication if two legal notice files with the same name differ in content.
    pub dedup_legal_notices_error_on_diff: bool,
    /// Plugin names explicitly disabled via `--disable-plugin`.
    pub disabled_plugins: BTreeSet<String>,
}

/// Complete configuration for linking a custom Java runtime image with [`crate::ImageLinker`].
pub struct JlinkOptions {
    /// Search paths containing `.jmod` files, modular `.jar` files, or exploded module directories.
    pub module_paths: Vec<PathBuf>,
    /// Root module names to resolve (`--add-modules`; may include `ALL-MODULE-PATH`).
    pub add_modules: Vec<String>,
    /// Modules limiting the observable universe (`--limit-modules`).
    pub limit_modules: Vec<String>,
    /// Bind observable service provider modules (`--bind-services`).
    pub bind_services: bool,
    /// Target output directory for the generated runtime image (`--output`).
    pub output: PathBuf,
    /// Target byte order of the generated `lib/modules` `JImage` (`--endian`).
    pub endian: Endian,
    /// Launcher commands to generate under `$OUTPUT/bin/` (`--launcher`).
    pub launchers: Vec<LauncherSpec>,
    /// Suppress errors for signed modular `JAR`s and drop signature metadata (`--ignore-signing-information`).
    pub ignore_signing_information: bool,
    /// Optional path to write effective `jlink` options (`--save-opts`).
    pub save_opts: Option<PathBuf>,
    /// Raw CLI arguments recorded for `--save-opts` when invoked via CLI.
    pub saved_args: Option<Vec<String>>,
    /// Built-in plugin configuration.
    pub plugins: PluginOptions,
    /// Extra key-value properties written into `$OUTPUT/release`.
    pub release_properties: IndexMap<String, String>,
    /// User-supplied custom [`Plugin`] implementations executed alongside built-in plugins.
    pub custom_plugins: Vec<Box<dyn Plugin>>,
}

impl fmt::Debug for JlinkOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JlinkOptions")
            .field("module_paths", &self.module_paths)
            .field("add_modules", &self.add_modules)
            .field("limit_modules", &self.limit_modules)
            .field("bind_services", &self.bind_services)
            .field("output", &self.output)
            .field("endian", &self.endian)
            .field("launchers", &self.launchers)
            .field(
                "ignore_signing_information",
                &self.ignore_signing_information,
            )
            .field("save_opts", &self.save_opts)
            .field("saved_args", &self.saved_args)
            .field("plugins", &self.plugins)
            .field("release_properties", &self.release_properties)
            .field("custom_plugins", &self.custom_plugins.len())
            .finish()
    }
}

/// Fluent builder for constructing validated [`JlinkOptions`].
///
/// # Examples
///
/// ```rust,no_run
/// use ristretto_jimage::{Compression, Endian};
/// use ristretto_jlink::{ImageLinker, JlinkBuilder};
///
/// let options = JlinkBuilder::new()
///     .module_path("/path/to/jdk/jmods")
///     .add_modules(["java.base", "java.logging"])
///     .strip_debug(true)
///     .compression(Compression::ZIP_DEFAULT)
///     .endian(Endian::Little)
///     .no_header_files(true)
///     .no_man_pages(true)
///     .output("./custom-runtime")
///     .build()?;
///
/// let report = ImageLinker::new(options).link()?;
/// println!("Linked {} modules", report.modules.len());
/// # Ok::<(), ristretto_jlink::Error>(())
/// ```
#[derive(Default)]
pub struct JlinkBuilder {
    module_paths: Vec<PathBuf>,
    add_modules: Vec<String>,
    limit_modules: Vec<String>,
    bind_services: bool,
    output: Option<PathBuf>,
    endian: Option<Endian>,
    launchers: Vec<LauncherSpec>,
    ignore_signing_information: bool,
    save_opts: Option<PathBuf>,
    saved_args: Option<Vec<String>>,
    plugins: PluginOptions,
    release_properties: IndexMap<String, String>,
    custom_plugins: Vec<Box<dyn Plugin>>,
}

impl fmt::Debug for JlinkBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JlinkBuilder")
            .field("module_paths", &self.module_paths)
            .field("add_modules", &self.add_modules)
            .field("limit_modules", &self.limit_modules)
            .field("bind_services", &self.bind_services)
            .field("output", &self.output)
            .field("endian", &self.endian)
            .field("launchers", &self.launchers)
            .field(
                "ignore_signing_information",
                &self.ignore_signing_information,
            )
            .field("save_opts", &self.save_opts)
            .field("saved_args", &self.saved_args)
            .field("plugins", &self.plugins)
            .field("release_properties", &self.release_properties)
            .field("custom_plugins", &self.custom_plugins.len())
            .finish()
    }
}

impl JlinkBuilder {
    /// Create a new [`JlinkBuilder`] with `OpenJDK`-compatible defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a directory or module artifact path to `--module-path`.
    #[must_use]
    pub fn module_path(mut self, path: impl AsRef<Path>) -> Self {
        self.module_paths.push(path.as_ref().to_path_buf());
        self
    }

    /// Append multiple paths to `--module-path`.
    #[must_use]
    pub fn module_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        for p in paths {
            self.module_paths.push(p.as_ref().to_path_buf());
        }
        self
    }

    /// Add a root module to `--add-modules` (may be `"ALL-MODULE-PATH"`).
    #[must_use]
    pub fn add_module(mut self, module: impl Into<String>) -> Self {
        self.add_modules.push(module.into());
        self
    }

    /// Add multiple root modules to `--add-modules`.
    #[must_use]
    pub fn add_modules<I, S>(mut self, modules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for m in modules {
            self.add_modules.push(m.into());
        }
        self
    }

    /// Add a module to `--limit-modules`.
    #[must_use]
    pub fn limit_module(mut self, module: impl Into<String>) -> Self {
        self.limit_modules.push(module.into());
        self
    }

    /// Add multiple modules to `--limit-modules`.
    #[must_use]
    pub fn limit_modules<I, S>(mut self, modules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for m in modules {
            self.limit_modules.push(m.into());
        }
        self
    }

    /// Enable or disable `--bind-services`.
    #[must_use]
    pub const fn bind_services(mut self, enabled: bool) -> Self {
        self.bind_services = enabled;
        self
    }

    /// Set the target `--output` directory.
    #[must_use]
    pub fn output(mut self, path: impl AsRef<Path>) -> Self {
        self.output = Some(path.as_ref().to_path_buf());
        self
    }

    /// Set the `JImage` byte order (`--endian`). Defaults to host native endianness.
    #[must_use]
    pub const fn endian(mut self, endian: Endian) -> Self {
        self.endian = Some(endian);
        self
    }

    /// Register a launcher specification (`--launcher`).
    #[must_use]
    pub fn launcher(mut self, spec: LauncherSpec) -> Self {
        self.launchers.push(spec);
        self
    }

    /// Enable or disable `--strip-debug` / `--strip-java-debug-attributes`.
    #[must_use]
    pub const fn strip_debug(mut self, enabled: bool) -> Self {
        self.plugins.strip_debug = enabled;
        self
    }

    /// Configure `JImage` resource compression (`--compress`).
    #[must_use]
    pub fn compression(mut self, compression: Compression) -> Self {
        let raw = match compression {
            Compression::None => "zip-0".to_string(),
            Compression::Zip(lvl) => format!("zip-{lvl}"),
        };
        self.plugins.compression = Some(CompressionSpec {
            compression,
            filter: None,
            legacy: false,
            raw,
        });
        self
    }

    /// Configure a full [`CompressionSpec`] including optional `:filter=<pattern-list>`.
    #[must_use]
    pub fn compression_spec(mut self, spec: CompressionSpec) -> Self {
        self.plugins.compression = Some(spec);
        self
    }

    /// Exclude `include/` header files (`--no-header-files`).
    #[must_use]
    pub const fn no_header_files(mut self, enabled: bool) -> Self {
        self.plugins.no_header_files = enabled;
        self
    }

    /// Exclude `man/` pages (`--no-man-pages`).
    #[must_use]
    pub const fn no_man_pages(mut self, enabled: bool) -> Self {
        self.plugins.no_man_pages = enabled;
        self
    }

    /// Exclude native commands from JMOD archives (`--strip-native-commands`).
    #[must_use]
    pub const fn strip_native_commands(mut self, enabled: bool) -> Self {
        self.plugins.strip_native_commands = enabled;
        self
    }

    /// Add `--exclude-files` patterns.
    #[must_use]
    pub fn exclude_files(mut self, patterns: PatternList) -> Self {
        self.plugins.exclude_files.extend_from(patterns);
        self
    }

    /// Add `--exclude-resources` patterns.
    #[must_use]
    pub fn exclude_resources(mut self, patterns: PatternList) -> Self {
        self.plugins.exclude_resources.extend_from(patterns);
        self
    }

    /// Set BCP-47 language tags to retain in `jdk.localedata` (`--include-locales`).
    #[must_use]
    pub fn include_locales<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for tag in tags {
            self.plugins.include_locales.push(tag.into());
        }
        self
    }

    /// Embed default VM options (`--add-options`).
    #[must_use]
    pub fn add_options(mut self, options: impl Into<String>) -> Self {
        self.plugins.add_options.push(options.into());
        self
    }

    /// Override `java.vendor.version` (`--vendor-version`).
    #[must_use]
    pub fn vendor_version(mut self, version: impl Into<String>) -> Self {
        self.plugins.vendor_version = Some(version.into());
        self
    }

    /// Override `java.vendor.url.bug` (`--vendor-bug-url`).
    #[must_use]
    pub fn vendor_bug_url(mut self, url: impl Into<String>) -> Self {
        self.plugins.vendor_bug_url = Some(url.into());
        self
    }

    /// Override VM crash bug URL (`--vendor-vm-bug-url`).
    #[must_use]
    pub fn vendor_vm_bug_url(mut self, url: impl Into<String>) -> Self {
        self.plugins.vendor_vm_bug_url = Some(url.into());
        self
    }

    /// Enable `--dedup-legal-notices`.
    #[must_use]
    pub const fn dedup_legal_notices(mut self, enabled: bool, error_on_diff: bool) -> Self {
        self.plugins.dedup_legal_notices = enabled;
        self.plugins.dedup_legal_notices_error_on_diff = error_on_diff;
        self
    }

    /// Disable a named plugin (`--disable-plugin`).
    #[must_use]
    pub fn disable_plugin(mut self, plugin_name: impl Into<String>) -> Self {
        self.plugins.disabled_plugins.insert(plugin_name.into());
        self
    }

    /// Suppress errors for signed modular `JAR`s and strip signature metadata
    /// (`--ignore-signing-information`).
    #[must_use]
    pub const fn ignore_signing_information(mut self, enabled: bool) -> Self {
        self.ignore_signing_information = enabled;
        self
    }

    /// Save effective `jlink` options to `path` (`--save-opts`).
    #[must_use]
    pub fn save_opts(mut self, path: impl AsRef<Path>) -> Self {
        self.save_opts = Some(path.as_ref().to_path_buf());
        self
    }

    /// Attach raw CLI arguments to emit when `--save-opts` is enabled.
    #[must_use]
    pub fn saved_args(mut self, args: Vec<String>) -> Self {
        self.saved_args = Some(args);
        self
    }

    /// Add an explicit property to the generated `$OUTPUT/release` file.
    #[must_use]
    pub fn release_property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.release_properties.insert(key.into(), value.into());
        self
    }

    /// Register a custom [`Plugin`] implementation to run during linking.
    #[must_use]
    pub fn plugin(mut self, plugin: impl Plugin + 'static) -> Self {
        self.custom_plugins.push(Box::new(plugin));
        self
    }

    /// Validate and construct [`JlinkOptions`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingOutput`] if `--output` was not set, or [`Error::InvalidOption`]
    /// if a configured compression level is out of range.
    pub fn build(self) -> Result<JlinkOptions> {
        let Some(output) = self.output else {
            return Err(Error::MissingOutput);
        };
        if let Some(comp) = &self.plugins.compression
            && let Compression::Zip(level) = comp.compression
            && level > 9
        {
            return Err(Error::InvalidOption(format!(
                "invalid compression level: zip-{level}"
            )));
        }

        Ok(JlinkOptions {
            module_paths: self.module_paths,
            add_modules: self.add_modules,
            limit_modules: self.limit_modules,
            bind_services: self.bind_services,
            output,
            endian: self.endian.unwrap_or_else(Endian::native),
            launchers: self.launchers,
            ignore_signing_information: self.ignore_signing_information,
            save_opts: self.save_opts,
            saved_args: self.saved_args,
            plugins: self.plugins,
            release_properties: self.release_properties,
            custom_plugins: self.custom_plugins,
        })
    }
}
