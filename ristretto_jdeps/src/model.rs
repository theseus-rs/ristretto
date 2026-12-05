//! Structured data model for `jdeps` configuration, dependency graphs, reports, and module
//! suggestions.

use crate::descriptor::display_package;
use crate::module_info::{ModuleDescriptor, ModuleRequires};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Output detail level for standard `jdeps` analysis.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Verbosity {
    /// Print archive/module summary edges only (`-s` / `-summary`).
    Summary,
    /// Print summary plus package-level dependencies (default / `-verbose:package`).
    #[default]
    Package,
    /// Print summary plus class-level dependencies (`-verbose:class`).
    Class,
    /// Print all class-level dependencies with `-filter:none` (`-v` / `-verbose`).
    Verbose,
}

/// Built-in scope filter controlling which internal dependencies are hidden.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FilterScope {
    /// Hide dependencies within the same package (`-filter:package`, default).
    #[default]
    Package,
    /// Hide dependencies within the same archive (`-filter:archive`).
    Archive,
    /// Hide dependencies within the same module (`-filter:module`).
    Module,
    /// Do not filter by package, archive, or module (`-filter:none`).
    None,
}

/// Primary analysis mode selected on the CLI or library API.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AnalysisMode {
    /// Standard dependency listing (default, `-s`, `-v`, `-verbose:*`, `-P`).
    #[default]
    Standard,
    /// Report class-level dependencies on JDK internal APIs (`-jdkinternals`).
    JdkInternals,
    /// Report unresolved/missing class dependencies (`--missing-deps`).
    MissingDeps,
    /// List required modules and encapsulated JDK packages (`--list-deps`).
    ListDeps,
    /// List transitively reduced module dependencies (`--list-reduced-deps`).
    ListReducedDeps,
    /// Print comma-separated reduced module names for `jlink` (`--print-module-deps`).
    PrintModuleDeps,
    /// Verify module descriptors against bytecode dependencies (`--check`).
    Check,
    /// Generate `module-info.java` suggestions (`--generate-module-info`).
    GenerateModuleInfo,
    /// Generate `open module` `module-info.java` suggestions (`--generate-open-module`).
    GenerateOpenModule,
    /// Compute inverse transitive dependencies (`-I` / `--inverse`).
    Inverse,
}

/// Configuration options for [`crate::Analyzer`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors OpenJDK 25 jdeps independent boolean flags directly"
)]
pub struct AnalysisOptions {
    /// Output verbosity level.
    pub verbosity: Verbosity,
    /// Scope filter (`-filter:package`, `-filter:archive`, `-filter:module`, `-filter:none`).
    pub filter_scope: FilterScope,
    /// Restrict analysis strictly to public/protected APIs (`-apionly` / `--api-only`).
    pub api_only: bool,
    /// Annotate dependencies with compact profile / module metadata (`-P` / `-profile`).
    pub show_profile: bool,
    /// Recursively follow dependencies across classpath/module-path archives (`-R` / `--recursive`).
    pub recursive: bool,
    /// Explicitly disable recursive traversal (`--no-recursive`).
    pub no_recursive: bool,
    /// Compile-time transitive view (`--compile-time`): analyze entire referenced archives.
    pub compile_time: bool,
    /// Suppress error on missing dependencies in module-list modes (`--ignore-missing-deps`).
    pub ignore_missing_deps: bool,
    /// Suppress warning footers (`-q` / `-quiet`).
    pub quiet: bool,
    /// Restrict output to target packages matching any listed package name (`-p` / `--package`).
    pub filter_packages: Vec<String>,
    /// Restrict output to targets matching a regular expression (`-e` / `--regex`).
    pub filter_regex: Option<String>,
    /// Restrict output to targets in any listed module (`--require`).
    pub filter_requires: Vec<String>,
    /// Exclude targets matching a regular expression (`-f` / `-filter`).
    pub exclude_regex: Option<String>,
    /// Restrict analyzed origin classes to those matching a regex (`-include`).
    pub include_regex: Option<String>,
    /// Primary analysis mode.
    pub mode: AnalysisMode,
}

impl AnalysisOptions {
    /// Set the output verbosity level.
    #[must_use]
    pub fn with_verbosity(mut self, verbosity: Verbosity) -> Self {
        self.verbosity = verbosity;
        if verbosity == Verbosity::Verbose {
            self.filter_scope = FilterScope::None;
        }
        self
    }

    /// Set the scope filter.
    #[must_use]
    pub fn with_filter_scope(mut self, scope: FilterScope) -> Self {
        self.filter_scope = scope;
        self
    }

    /// Enable or disable `-apionly` mode.
    #[must_use]
    pub fn with_api_only(mut self, api_only: bool) -> Self {
        self.api_only = api_only;
        self
    }

    /// Enable or disable `-P` / `-profile` output.
    #[must_use]
    pub fn with_show_profile(mut self, show_profile: bool) -> Self {
        self.show_profile = show_profile;
        self
    }

    /// Enable or disable recursive dependency traversal.
    #[must_use]
    pub fn with_recursive(mut self, recursive: bool) -> Self {
        self.recursive = recursive;
        if recursive {
            self.filter_scope = FilterScope::None;
        }
        self
    }

    /// Set the primary [`AnalysisMode`].
    #[must_use]
    pub fn with_mode(mut self, mode: AnalysisMode) -> Self {
        self.mode = mode;
        self
    }

    /// Enable or disable `--ignore-missing-deps`.
    #[must_use]
    pub fn with_ignore_missing_deps(mut self, ignore: bool) -> Self {
        self.ignore_missing_deps = ignore;
        self
    }

    /// Enable or disable `-q` / `-quiet`.
    #[must_use]
    pub fn with_quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// Return whether any explicit target inclusion filter (`-p`, `-e`, `--require`) is active.
    #[must_use]
    pub fn has_target_filter(&self) -> bool {
        !self.filter_packages.is_empty()
            || self.filter_regex.is_some()
            || !self.filter_requires.is_empty()
    }

    /// Return whether transitive traversal over classpath/module-path archives is active.
    #[must_use]
    pub fn is_effectively_recursive(&self) -> bool {
        if self.no_recursive {
            return false;
        }
        self.recursive
            || self.compile_time
            || matches!(
                self.mode,
                AnalysisMode::ListDeps
                    | AnalysisMode::ListReducedDeps
                    | AnalysisMode::PrintModuleDeps
                    | AnalysisMode::Inverse
            )
    }

    /// Return whether detail rows are printed at class granularity.
    #[must_use]
    pub fn is_class_level(&self) -> bool {
        matches!(self.verbosity, Verbosity::Class | Verbosity::Verbose)
            || matches!(
                self.mode,
                AnalysisMode::JdkInternals | AnalysisMode::MissingDeps
            )
    }
}

/// Classification of the owner/resolution of a referenced class or package.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TargetKind {
    /// Resolved to an archive (JAR, directory, or `.class` file) on the input or classpath.
    Archive {
        /// Short display name (e.g., `mylib.jar`, `out`, `Main.class`).
        name: String,
        /// Full filesystem path when known (printed in summary lines).
        path: Option<String>,
    },
    /// Resolved to an exported package in a JPMS module (JDK or application module).
    Module {
        /// Module name (e.g., `java.base`, `java.sql`).
        name: String,
    },
    /// Resolved to a JDK internal or unsupported API in a system module.
    JdkInternal {
        /// Owning JDK system module name (e.g., `java.base`, `jdk.unsupported`).
        module: String,
    },
    /// Could not be resolved on the classpath, module path, or system runtime.
    NotFound,
}

impl TargetKind {
    /// Return `true` if this target could not be resolved.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }

    /// Return `true` if this target is a JDK internal API.
    #[must_use]
    pub fn is_jdk_internal(&self) -> bool {
        matches!(self, Self::JdkInternal { .. })
    }

    /// Return the owning JPMS module name, if any.
    #[must_use]
    pub fn module_name(&self) -> Option<&str> {
        match self {
            Self::Module { name } => Some(name.as_str()),
            Self::JdkInternal { module } => Some(module.as_str()),
            Self::Archive { .. } | Self::NotFound => None,
        }
    }

    /// Return the short archive/module display label used in detail columns and DOT nodes.
    #[must_use]
    pub fn detail_label(&self) -> String {
        match self {
            Self::Archive { name, .. } | Self::Module { name } => name.clone(),
            Self::JdkInternal { module } => format!("JDK internal API ({module})"),
            Self::NotFound => "not found".to_string(),
        }
    }

    /// Return the summary-line target label (`<module>`, full archive path, or `not found`).
    #[must_use]
    pub fn summary_label(&self) -> &str {
        match self {
            Self::Archive { name, path } => path.as_deref().unwrap_or(name.as_str()),
            Self::Module { name } => name.as_str(),
            Self::JdkInternal { module } => module.as_str(),
            Self::NotFound => "not found",
        }
    }

    /// Return the sort key used to order summary targets consistently with `OpenJDK`.
    #[must_use]
    pub fn sort_key(&self) -> &str {
        match self {
            Self::Archive { name, .. } | Self::Module { name } => name.as_str(),
            Self::JdkInternal { module } => module.as_str(),
            Self::NotFound => "not found",
        }
    }

    /// Collapse `JdkInternal { module }` into `Module { name: module }` for summary headers.
    #[must_use]
    pub fn into_summary_kind(&self) -> Self {
        match self {
            Self::JdkInternal { module } => Self::Module {
                name: module.clone(),
            },
            other => other.clone(),
        }
    }
}

/// Resolution metadata attached to a dependency edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DependencyTarget {
    /// Classification of the owning archive, module, JDK internal API, or missing status.
    pub kind: TargetKind,
    /// Optional compact profile label populated when `-P` / `-profile` is enabled.
    pub profile: Option<String>,
}

impl DependencyTarget {
    /// Format the trailing location column for detail output.
    #[must_use]
    pub fn formatted_location(&self, show_profile: bool) -> String {
        let base = self.kind.detail_label();
        if show_profile && let Some(profile) = &self.profile {
            return format!("{base} ({profile})");
        }
        base
    }
}

/// A single class-to-class dependency edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassDependency {
    /// Binary name of the depending class (e.g., `com.example.App`).
    pub origin_class: String,
    /// Package of the depending class (`""` for unnamed).
    pub origin_package: String,
    /// Binary name of the referenced class (e.g., `java.util.List`).
    pub target_class: String,
    /// Package of the referenced class (`""` for unnamed).
    pub target_package: String,
    /// Resolved target location and classification.
    pub target: DependencyTarget,
    /// Whether this reference appears in the public/protected API signature.
    pub is_api: bool,
}

/// An aggregated package-to-package dependency edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageDependency {
    /// Depending package (`""` for unnamed).
    pub origin_package: String,
    /// Referenced package (`""` for unnamed).
    pub target_package: String,
    /// Resolved target location and classification.
    pub target: DependencyTarget,
}

impl PackageDependency {
    /// Display name of the origin package (`<unnamed>` if empty).
    #[must_use]
    pub fn origin_display(&self) -> &str {
        display_package(&self.origin_package)
    }

    /// Display name of the target package (`<unnamed>` if empty).
    #[must_use]
    pub fn target_display(&self) -> &str {
        display_package(&self.target_package)
    }
}

/// A detected dependency on a JDK internal or unsupported API.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct JdkInternalWarning {
    /// Archive containing the caller class.
    pub origin_archive: String,
    /// Binary name of the caller class.
    pub origin_class: String,
    /// Binary name of the JDK internal target class.
    pub target_class: String,
    /// Owning JDK system module (e.g., `java.base`, `jdk.unsupported`).
    pub target_module: String,
    /// Suggested public replacement API or JEP reference.
    pub replacement: String,
}

/// Dependency analysis results for a single archive (JAR, directory, `.class` file, or module).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArchiveAnalysis {
    /// Short display name (e.g., `app.jar`, `out`, `Main.class`, `java.logging`).
    pub name: String,
    /// Full path or URI of the archive when available.
    pub path: Option<String>,
    /// Named module identifier if this archive is a JPMS module.
    pub module_name: Option<String>,
    /// Whether this archive represents a named JPMS module.
    pub is_module: bool,
    /// Number of non-`module-info` classes analyzed in this archive.
    pub class_count: usize,
    /// Sorted, deduplicated summary targets (`archive -> target`).
    pub summary_targets: Vec<TargetKind>,
    /// Sorted, deduplicated package-level dependencies.
    pub package_dependencies: Vec<PackageDependency>,
    /// Sorted, deduplicated class-level dependencies.
    pub class_dependencies: Vec<ClassDependency>,
    /// JDK internal API dependencies found in this archive.
    pub jdk_internals: Vec<JdkInternalWarning>,
    /// Unresolved (`not found`) class dependencies found in this archive.
    pub missing_dependencies: Vec<ClassDependency>,
    /// All non-empty packages defined by classes in this archive.
    pub packages: BTreeSet<String>,
    /// Service providers discovered in `META-INF/services/*` (service -> implementations).
    pub service_providers: BTreeMap<String, Vec<String>>,
    /// Parsed `module-info.class` descriptor, if present.
    pub module_descriptor: Option<ModuleDescriptor>,
}

/// A suggested `requires` directive produced by `--generate-module-info` or `--check`.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SuggestedRequires {
    /// Required module name.
    pub module: String,
    /// Whether `requires transitive` is warranted (exposed in public/protected API).
    pub is_transitive: bool,
    /// Whether `requires static` applies.
    pub is_static: bool,
    /// Whether `requires mandated` applies (e.g., `java.base` in `--check`).
    pub is_mandated: bool,
}

impl SuggestedRequires {
    /// Format this directive as a Java `module-info.java` line (without leading indentation).
    #[must_use]
    pub fn to_directive(&self) -> String {
        let mut out = String::from("requires ");
        if self.is_mandated {
            out.push_str("mandated ");
        }
        if self.is_transitive {
            out.push_str("transitive ");
        }
        if self.is_static {
            out.push_str("static ");
        }
        out.push_str(&self.module);
        out.push(';');
        out
    }
}

/// Generated `module-info.java` suggestion for a JAR or directory archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleInfoSuggestion {
    /// Derived or declared module name.
    pub module_name: String,
    /// Whether to emit `open module`.
    pub is_open: bool,
    /// Required modules (excluding implicit `java.base`).
    pub requires: Vec<SuggestedRequires>,
    /// Packages to export (empty for `open module`).
    pub exports: Vec<String>,
    /// Service implementations from `META-INF/services/*`.
    pub provides: Vec<(String, Vec<String>)>,
}

impl ModuleInfoSuggestion {
    /// Render this suggestion as formatted `module-info.java` source code matching `OpenJDK`.
    #[must_use]
    pub fn to_java_source(&self) -> String {
        let mut out = String::new();
        if self.is_open {
            let _ = writeln!(out, "open module {} {{", self.module_name);
        } else {
            let _ = writeln!(out, "module {} {{", self.module_name);
        }

        for req in &self.requires {
            let _ = writeln!(out, "    {}", req.to_directive());
        }
        if !self.requires.is_empty() {
            out.push('\n');
        }

        if !self.is_open {
            for pkg in &self.exports {
                let _ = writeln!(out, "    exports {pkg};");
            }
            if !self.exports.is_empty() {
                out.push('\n');
            }
        }

        for (service, impls) in &self.provides {
            if impls.is_empty() {
                continue;
            }
            let service = service.replace('$', ".");
            let _ = writeln!(out, "    provides {service} with");
            for (idx, implementation) in impls.iter().enumerate() {
                let suffix = if idx + 1 == impls.len() { ";" } else { "," };
                let implementation = implementation.replace('$', ".");
                let _ = writeln!(out, "        {implementation}{suffix}");
            }
        }
        if self
            .provides
            .iter()
            .any(|(_, providers)| !providers.is_empty())
        {
            out.push('\n');
        }

        out.push_str("}\n");
        out
    }
}

/// Result of `--check <module>` comparing a module's declared descriptor against analyzed
/// dependencies and qualified export usage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleCheckResult {
    /// Checked module name.
    pub module_name: String,
    /// Location URI or path (e.g., `jrt:/java.sql` or `file:///...`).
    pub location: String,
    /// Declared `requires` directives from `module-info.class`.
    pub declared_requires: Vec<ModuleRequires>,
    /// Suggested `requires` directives computed from bytecode analysis.
    pub suggested_requires: Vec<SuggestedRequires>,
    /// Transitively reduced `requires` directives.
    pub reduced_requires: Vec<SuggestedRequires>,
    /// Qualified exports whose target modules do not reference the exported package.
    pub unused_qualified_exports: Vec<(String, Vec<String>)>,
}

impl ModuleCheckResult {
    /// Return `true` if the suggested/reduced requires differ from the declared module descriptor.
    #[must_use]
    pub fn has_differences(&self) -> bool {
        let declared: BTreeSet<(&str, bool)> = self
            .declared_requires
            .iter()
            .filter(|r| !r.is_synthetic)
            .map(|r| (r.module.as_str(), r.is_transitive))
            .collect();
        let reduced: BTreeSet<(&str, bool)> = self
            .reduced_requires
            .iter()
            .map(|r| (r.module.as_str(), r.is_transitive))
            .collect();
        declared != reduced
    }
}

/// Complete dependency analysis report returned by [`crate::Analyzer::analyze`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DependencyReport {
    /// Per-archive analysis results in deterministic order.
    pub archives: Vec<ArchiveAnalysis>,
    /// Module dependencies for `--list-deps` (includes `module/internal.pkg` entries).
    pub module_deps: Vec<String>,
    /// Transitively reduced module dependencies for `--list-reduced-deps`.
    pub reduced_module_deps: Vec<String>,
    /// Deduplicated reduced module names for `--print-module-deps`.
    pub module_names: Vec<String>,
    /// Inverse transitive dependency chains for `-I` / `--inverse` (`[root, dependent, ...]`).
    pub inverse_paths: Vec<Vec<String>>,
    /// Description label for inverse header (e.g., `matching packages [java.lang]`).
    pub inverse_header: Option<String>,
    /// Module check diagnostics for `--check`.
    pub module_checks: Vec<ModuleCheckResult>,
    /// Generated module descriptor suggestions for `--generate-module-info` / `--generate-open-module`.
    pub module_suggestions: Vec<ModuleInfoSuggestion>,
}

impl DependencyReport {
    /// Return `true` if any analyzed archive contains unresolved (`not found`) dependencies.
    #[must_use]
    pub fn has_missing_dependencies(&self) -> bool {
        self.archives
            .iter()
            .any(|archive| !archive.missing_dependencies.is_empty())
    }

    /// Collect all JDK internal API warnings across all analyzed archives.
    #[must_use]
    pub fn jdk_internal_warnings(&self) -> Vec<&JdkInternalWarning> {
        self.archives
            .iter()
            .flat_map(|archive| archive.jdk_internals.iter())
            .collect()
    }
}
