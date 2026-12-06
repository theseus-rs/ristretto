//! Java compliant `jnativescan` static native-access scanner library and CLI.
//!
//! `ristretto_jnativescan` parses Java `.class` files via [`ristretto_classfile`], detects
//! `native` method declarations (`ACC_NATIVE`) and bytecode invocations of restricted JDK methods
//! (JNI library loading and Foreign Function & Memory APIs across `OpenJDK` releases 8–25), and
//! formats `OpenJDK` 25 compatible tree reports and `--print-native-access` module lists.
//!
//! When built with `default-features = false`, the library has zero filesystem or archive
//! dependencies and compiles cleanly for `wasm32-unknown-unknown` and `wasm32-wasip3`.
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_jnativescan::{ScanOptions, format_report, scan_bytes};
//!
//! let bytes = std::fs::read("NativeDemo.class")?;
//! let options = ScanOptions::default();
//! let report = scan_bytes(&bytes, &options)?;
//! println!("{}", format_report(&report));
//! # Ok::<(), ristretto_jnativescan::Error>(())
//! ```

#![forbid(unsafe_code)]

#[cfg(feature = "cli")]
pub mod cli;
pub mod descriptor;
mod error;
mod formatter;
mod model;
pub mod module_info;
pub mod release;
mod restricted;
mod scanner;

pub use error::{Error, Result};
pub use formatter::{
    format_diagnostics, format_native_access, format_report, write_diagnostics,
    write_native_access, write_report,
};
pub use model::{
    ALL_UNNAMED, ClassReport, MethodRef, MethodReport, ModuleReport, NativeAccessKind,
    ScanDiagnostic, ScanOptions, ScanReport,
};
pub use module_info::{
    ALL_MODULE_PATH, ModuleDescriptor, ModuleRequires, derive_automatic_module_name,
    is_system_module, resolve_modules,
};
pub use release::{
    DEFAULT_RELEASE, MAX_RELEASE, MIN_RELEASE, ReleaseVersion, validate_release_number,
};
pub use restricted::{
    CT_SYM_RESTRICTED_ANNOTATION_DESCRIPTOR, RESTRICTED_ANNOTATION_DESCRIPTOR, RestrictedMethods,
};
pub use scanner::{Scanner, SourceInput};

use ristretto_classfile::ClassFile;

/// Scan a single parsed [`ClassFile`] using `options`.
///
/// The resulting [`ScanReport`] places any findings under a synthetic [`ModuleReport`] whose path
/// is `<SimpleClassName>.class` and module name is [`ALL_UNNAMED`].
///
/// # Errors
///
/// Returns [`Error::UnsupportedRelease`] if [`ScanOptions::release`] is unsupported, or
/// [`Error::ClassFile`] if required constant-pool entries cannot be resolved.
pub fn scan_class_file(class_file: &ClassFile<'_>, options: &ScanOptions) -> Result<ScanReport> {
    let scanner = Scanner::new(options.clone())?;
    let Some(class_report) = scanner.scan_class_file(class_file)? else {
        return Ok(ScanReport::default());
    };
    let short_name = class_report
        .class_name
        .rsplit('.')
        .next()
        .unwrap_or(&class_report.class_name);
    let path = format!("{short_name}.class");
    Ok(ScanReport {
        modules: vec![ModuleReport {
            path,
            module_name: ALL_UNNAMED.to_string(),
            classes: vec![class_report],
        }],
        diagnostics: Vec::new(),
    })
}

/// Parse and scan raw `.class` bytes using `options`.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` is not a valid class file, or
/// [`Error::UnsupportedRelease`] if [`ScanOptions::release`] is unsupported.
pub fn scan_bytes(bytes: &[u8], options: &ScanOptions) -> Result<ScanReport> {
    let class_file = ClassFile::from_slice(bytes)?;
    scan_class_file(&class_file, options)
}

/// Scan an in-memory collection of raw `.class` byte slices belonging to a single logical source
/// (`source_path`, `module_name`).
///
/// Pass [`ALL_UNNAMED`] as `module_name` for classpath / unnamed-module classes.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` payload fails to parse, or
/// [`Error::UnsupportedRelease`] if [`ScanOptions::release`] is unsupported.
pub fn scan_classes(
    source_path: &str,
    module_name: &str,
    classes: &[&[u8]],
    options: &ScanOptions,
) -> Result<ScanReport> {
    let scanner = Scanner::new(options.clone())?;
    let source = SourceInput::new(
        source_path,
        module_name,
        classes.iter().map(|bytes| bytes.to_vec()).collect(),
    );
    scanner.scan_sources(&[source])
}

/// Scan an in-memory collection of raw `.class` byte slices and return both the structured
/// [`ScanReport`] and formatted `OpenJDK` 25 text output (respecting
/// [`ScanOptions::print_native_access`]).
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` payload fails to parse, or
/// [`Error::UnsupportedRelease`] if [`ScanOptions::release`] is unsupported.
pub fn scan_and_format_classes(
    source_path: &str,
    module_name: &str,
    classes: &[&[u8]],
    options: &ScanOptions,
) -> Result<(ScanReport, String)> {
    let report = scan_classes(source_path, module_name, classes, options)?;
    let formatted = if options.print_native_access {
        format_native_access(&report)
    } else {
        format_report(&report)
    };
    Ok((report, formatted))
}
