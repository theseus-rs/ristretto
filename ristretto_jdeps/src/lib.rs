//! Java compliant `jdeps` static bytecode dependency analyzer library and CLI.
//!
//! `ristretto_jdeps` parses Java `.class` files via [`ristretto_classfile`], extracts every static
//! bytecode type reference (superclasses, interfaces, constant pool entries, descriptors, generic
//! `Signature` attributes, exceptions, annotations, type annotations, `AnnotationDefault`,
//! `BootstrapMethods`, `Record` components, `PermittedSubclasses`, `NestHost`/`NestMembers`,
//! `EnclosingMethod`, and `InnerClasses`), resolves targets against archives and JPMS modules, and
//! produces structured dependency graphs, `OpenJDK`-compatible text reports, Graphviz DOT graphs,
//! and `module-info.java` suggestions.
//!
//! When built with `default-features = false`, the library has zero filesystem or native archive
//! dependencies and compiles cleanly for `wasm32-wasip3` (used directly by the browser playground).
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_jdeps::{AnalysisOptions, Verbosity, analyze_bytes, format_report};
//!
//! let bytes = std::fs::read("HelloWorld.class")?;
//! let options = AnalysisOptions::default().with_verbosity(Verbosity::Verbose);
//! let report = analyze_bytes(&bytes, &options)?;
//! println!("{}", format_report(&report, &options));
//! # Ok::<(), ristretto_jdeps::Error>(())
//! ```

#![forbid(unsafe_code)]

mod analyzer;
#[cfg(feature = "cli")]
pub mod cli;
pub mod descriptor;
mod error;
mod extractor;
mod formatter;
pub mod jdk;
mod model;
mod module_info;

pub use analyzer::{Analyzer, ArchiveInput};
pub use error::{Error, Result};
pub use extractor::{ExtractedClass, extract_bytes, extract_class};
pub use formatter::{
    format_dot_archive, format_dot_summary, format_missing_deps_error, format_report, write_report,
};
pub use model::{
    AnalysisMode, AnalysisOptions, ArchiveAnalysis, ClassDependency, DependencyReport,
    DependencyTarget, FilterScope, JdkInternalWarning, ModuleCheckResult, ModuleInfoSuggestion,
    PackageDependency, SuggestedRequires, TargetKind, Verbosity,
};
pub use module_info::{
    ModuleDescriptor, ModuleExport, ModuleIndex, ModuleOpens, ModuleProvides, ModuleRequires,
    derive_automatic_module_name,
};

use ristretto_classfile::ClassFile;

/// Analyze a single parsed [`ClassFile`] using the built-in `OpenJDK` [`ModuleIndex`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if required constant pool entries cannot be resolved or
/// [`Error::Regex`] if an invalid filter regex is configured in `options`.
pub fn analyze_class_file(
    class_file: &ClassFile<'_>,
    options: &AnalysisOptions,
) -> Result<DependencyReport> {
    let class_name = class_file.class_name().map_or_else(
        |_| "unknown".to_string(),
        |s| descriptor::internal_to_binary(&s.to_str_lossy()),
    );
    let short_name = class_name.rsplit('.').next().unwrap_or(&class_name);
    let archive_name = format!("{short_name}.class");
    let input = ArchiveInput::from_class_files(archive_name, &[class_file])?;
    Analyzer::new(options.clone()).analyze(&[input])
}

/// Parse and analyze raw `.class` bytes using the built-in `OpenJDK` [`ModuleIndex`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` is not a valid class file or [`Error::Regex`] if an
/// invalid filter regex is configured in `options`.
pub fn analyze_bytes(bytes: &[u8], options: &AnalysisOptions) -> Result<DependencyReport> {
    let class_file = ClassFile::from_slice(bytes)?;
    analyze_class_file(&class_file, options)
}

/// Analyze an in-memory collection of `(class_name, class_bytes)` pairs using the built-in
/// `OpenJDK` [`ModuleIndex`].
///
/// This pure-Rust, zero-filesystem entry point is designed for WebAssembly and embedded Rust
/// callers (such as the Ristretto browser playground).
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` entry fails to parse or [`Error::Regex`] if an
/// invalid filter regex is configured in `options`.
pub fn analyze_classes(
    archive_name: &str,
    classes: &[(&str, &[u8])],
    options: &AnalysisOptions,
) -> Result<DependencyReport> {
    let index = ModuleIndex::builtin_jdk();
    analyze_classes_with_index(archive_name, classes, &index, options)
}

/// Analyze an in-memory collection of `(class_name, class_bytes)` pairs with an explicit
/// [`ModuleIndex`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` entry fails to parse or [`Error::Regex`] if an
/// invalid filter regex is configured in `options`.
pub fn analyze_classes_with_index(
    archive_name: &str,
    classes: &[(&str, &[u8])],
    module_index: &ModuleIndex,
    options: &AnalysisOptions,
) -> Result<DependencyReport> {
    let input = ArchiveInput::from_class_bytes(archive_name, classes)?;
    Analyzer::with_module_index(options.clone(), module_index.clone()).analyze(&[input])
}

/// Analyze an in-memory collection of `(class_name, class_bytes)` pairs and return both the
/// structured [`DependencyReport`] and formatted `OpenJDK`-compatible `jdeps` text output.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` entry fails to parse or [`Error::Regex`] if an
/// invalid filter regex is configured in `options`.
pub fn analyze_and_format_classes(
    archive_name: &str,
    classes: &[(&str, &[u8])],
    options: &AnalysisOptions,
) -> Result<(DependencyReport, String)> {
    let report = analyze_classes(archive_name, classes, options)?;
    let formatted = format_report(&report, options);
    Ok((report, formatted))
}
