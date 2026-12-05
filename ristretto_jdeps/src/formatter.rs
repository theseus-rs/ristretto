//! `OpenJDK`-compatible text formatters and Graphviz DOT output generators for
//! [`DependencyReport`].

use crate::error::Result;
use crate::jdk::JDK_INTERNALS_WARNING;
use crate::model::{
    AnalysisMode, AnalysisOptions, ArchiveAnalysis, DependencyReport, ModuleCheckResult,
    TargetKind, Verbosity,
};
use std::collections::BTreeMap;
use std::fmt::Write;

/// Format a [`DependencyReport`] into `OpenJDK` `jdeps` text output.
#[must_use]
pub fn format_report(report: &DependencyReport, options: &AnalysisOptions) -> String {
    let mut output = String::new();
    let _ = write_report(&mut output, report, options);
    output
}

/// Write a formatted [`DependencyReport`] into `writer`.
///
/// # Errors
///
/// Returns [`crate::Error::Fmt`] if writing to `writer` fails.
pub fn write_report<W: Write>(
    writer: &mut W,
    report: &DependencyReport,
    options: &AnalysisOptions,
) -> Result<()> {
    match options.mode {
        AnalysisMode::ListDeps => {
            for entry in &report.module_deps {
                writeln!(writer, "   {entry}")?;
            }
            return Ok(());
        }
        AnalysisMode::ListReducedDeps => {
            for entry in &report.reduced_module_deps {
                writeln!(writer, "   {entry}")?;
            }
            return Ok(());
        }
        AnalysisMode::PrintModuleDeps => {
            if !report.module_names.is_empty() {
                writeln!(writer, "{}", report.module_names.join(","))?;
            }
            return Ok(());
        }
        AnalysisMode::Check => {
            for check in &report.module_checks {
                write_module_check(writer, check)?;
            }
            return Ok(());
        }
        AnalysisMode::Inverse => {
            write_inverse(writer, report)?;
            return Ok(());
        }
        AnalysisMode::GenerateModuleInfo | AnalysisMode::GenerateOpenModule => {
            for suggestion in &report.module_suggestions {
                writer.write_str(&suggestion.to_java_source())?;
            }
            return Ok(());
        }
        AnalysisMode::Standard | AnalysisMode::JdkInternals | AnalysisMode::MissingDeps => {}
    }

    for archive in &report.archives {
        write_archive_analysis(writer, archive, options)?;
    }

    if options.mode == AnalysisMode::JdkInternals && !options.quiet {
        let warnings = report.jdk_internal_warnings();
        if !warnings.is_empty() {
            writeln!(writer)?;
            writeln!(writer, "{JDK_INTERNALS_WARNING}")?;
            writeln!(writer)?;
            writeln!(writer, "{:<40} Suggested Replacement", "JDK Internal API")?;
            writeln!(writer, "{:<40} ---------------------", "----------------")?;
            let mut replacements: BTreeMap<&str, &str> = BTreeMap::new();
            for warning in warnings {
                replacements
                    .entry(warning.target_class.as_str())
                    .or_insert(warning.replacement.as_str());
            }
            for (api, replacement) in replacements {
                writeln!(writer, "{api:<40} {replacement}")?;
            }
        }
    }

    Ok(())
}

/// Format missing-dependency error text for `--list-deps` / `--list-reduced-deps` /
/// `--print-module-deps` when `--ignore-missing-deps` is not set.
#[must_use]
pub fn format_missing_deps_error(report: &DependencyReport) -> String {
    let mut out = String::from(
        "Error: Missing dependencies: classes not found from the module path and classpath.\n\
         To suppress this error, use --ignore-missing-deps to continue.\n",
    );
    for archive in &report.archives {
        if archive.missing_dependencies.is_empty() {
            continue;
        }
        out.push('\n');
        let _ = writeln!(out, "{}", archive.name);
        for dep in &archive.missing_dependencies {
            let _ = writeln!(
                out,
                "   {:<50} -> {:<50} not found",
                dep.origin_class, dep.target_class
            );
        }
    }
    out
}

fn write_archive_analysis<W: Write>(
    writer: &mut W,
    archive: &ArchiveAnalysis,
    options: &AnalysisOptions,
) -> Result<()> {
    for target in &archive.summary_targets {
        writeln!(writer, "{} -> {}", archive.name, target.summary_label())?;
    }

    if options.verbosity == Verbosity::Summary && options.mode == AnalysisMode::Standard {
        return Ok(());
    }

    if options.is_class_level() {
        for dep in &archive.class_dependencies {
            let loc = dep.target.formatted_location(options.show_profile);
            writeln!(
                writer,
                "   {:<50} -> {:<50} {loc}",
                dep.origin_class, dep.target_class
            )?;
        }
    } else {
        for dep in &archive.package_dependencies {
            let loc = dep.target.formatted_location(options.show_profile);
            writeln!(
                writer,
                "   {:<50} -> {:<50} {loc}",
                dep.origin_display(),
                dep.target_display()
            )?;
        }
    }

    Ok(())
}

fn write_module_check<W: Write>(writer: &mut W, check: &ModuleCheckResult) -> Result<()> {
    writeln!(writer, "{} ({})", check.module_name, check.location)?;
    writeln!(writer, "  [Module descriptor]")?;
    for req in &check.declared_requires {
        if req.is_synthetic {
            continue;
        }
        let mut line = String::from("    requires ");
        if req.is_mandated {
            line.push_str("mandated ");
        }
        if req.is_transitive {
            line.push_str("transitive ");
        }
        if req.is_static {
            line.push_str("static ");
        }
        line.push_str(&req.module);
        if let Some(version) = &req.version {
            let _ = write!(line, " (@{version})");
        }
        line.push(';');
        writeln!(writer, "{line}")?;
    }

    if check.has_differences() {
        writeln!(
            writer,
            "  [Suggested module descriptor for {}]",
            check.module_name
        )?;
        for req in &check.suggested_requires {
            writeln!(writer, "    {}", req.to_directive())?;
        }
        writeln!(
            writer,
            "  [Transitive reduced graph for {}]",
            check.module_name
        )?;
        for req in &check.reduced_requires {
            writeln!(writer, "    {}", req.to_directive())?;
        }
    }

    if !check.unused_qualified_exports.is_empty() {
        writeln!(
            writer,
            "  [Unused qualified exports in {}]",
            check.module_name
        )?;
        for (pkg, targets) in &check.unused_qualified_exports {
            writeln!(writer, "    exports {pkg} to {}", targets.join(","))?;
        }
    }

    writeln!(writer)?;
    Ok(())
}

fn write_inverse<W: Write>(writer: &mut W, report: &DependencyReport) -> Result<()> {
    if let Some(header) = &report.inverse_header {
        writeln!(writer)?;
        writeln!(writer, "{header}")?;
    }
    for path in &report.inverse_paths {
        writeln!(writer, "{}", path.join(" <- "))?;
    }
    Ok(())
}

/// Generate a Graphviz DOT graph for a single analyzed archive (`<archive>.dot`).
#[must_use]
pub fn format_dot_archive(archive: &ArchiveAnalysis, options: &AnalysisOptions) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "digraph \"{}\" {{", escape_dot(&archive.name));
    if let Some(path) = &archive.path {
        let _ = writeln!(out, "    // Path: {path}");
    }
    if options.is_class_level() {
        for dep in &archive.class_dependencies {
            let origin = format!("\"{}\"", escape_dot(&dep.origin_class));
            let loc = dep.target.formatted_location(options.show_profile);
            let _ = writeln!(
                out,
                "   {origin:<50} -> \"{} ({})\";",
                escape_dot(&dep.target_class),
                escape_dot(&loc)
            );
        }
    } else {
        for dep in &archive.package_dependencies {
            let origin = format!("\"{}\"", escape_dot(dep.origin_display()));
            let loc = dep.target.formatted_location(options.show_profile);
            let _ = writeln!(
                out,
                "   {origin:<50} -> \"{} ({})\";",
                escape_dot(dep.target_display()),
                escape_dot(&loc)
            );
        }
    }
    out.push_str("}\n");
    out
}

/// Generate the Graphviz DOT `summary.dot` graph across all archives in a [`DependencyReport`].
#[must_use]
pub fn format_dot_summary(report: &DependencyReport) -> String {
    let mut out = String::from("digraph \"summary\" {\n");
    for archive in &report.archives {
        let origin = format!("\"{}\"", escape_dot(&archive.name));
        for target in &archive.summary_targets {
            let rhs = match target {
                TargetKind::Module { name } => format!("\"{name} ({name})\""),
                TargetKind::JdkInternal { module } => format!("\"{module} ({module})\""),
                TargetKind::Archive { name, .. } => format!("\"{}\"", escape_dot(name)),
                TargetKind::NotFound => "\"not found\"".to_string(),
            };
            let _ = writeln!(out, "  {origin:<50} -> {rhs};");
        }
    }
    out.push_str("}\n");
    out
}

fn escape_dot(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}
