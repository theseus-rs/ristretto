//! Java compliant `jdeprscan` static deprecation scanner library and CLI.
//!
//! `ristretto_jdeprscan` parses Java `.class` files via [`ristretto_classfile`], scans them for
//! usages of deprecated Java SE APIs across releases 8 through 25 (or custom `@Deprecated`
//! catalogs scanned from runtime `JImage` / JAR / `.class` inputs), resolves class hierarchies for
//! inherited members and method overrides, and formats `OpenJDK` 25 compatible reports and
//! `--list` tables.
//!
//! When built with `default-features = false`, the library has zero filesystem or native archive
//! dependencies and compiles cleanly for `wasm32-unknown-unknown` and `wasm32-wasip3`.
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_jdeprscan::{ScanOptions, format_report, scan_bytes};
//!
//! let bytes = std::fs::read("MyApp.class")?;
//! let options = ScanOptions::default().with_release(25);
//! let report = scan_bytes(&bytes, &options)?;
//! println!("{}", format_report(&report, false));
//! # Ok::<(), ristretto_jdeprscan::Error>(())
//! ```

#![forbid(unsafe_code)]

mod catalog;
mod catalog_data;
#[cfg(feature = "cli")]
pub mod cli;
pub mod descriptor;
mod error;
mod formatter;
mod hierarchy;
mod hierarchy_data;
mod model;
mod scanner;

pub use catalog::{DeprecatedCatalog, extract_deprecated_annotation};
pub use error::{Error, Result};
pub use formatter::{
    format_list, format_list_entry, format_report, format_usage, write_list, write_list_entry,
    write_report, write_usage,
};
pub use hierarchy::{ClassProvider, ClassSummary, HierarchyResolver};
pub use model::{
    DEFAULT_RELEASE, DeprecatedEntry, DeprecatedKind, DeprecationUsage, MAX_RELEASE,
    MIN_FOR_REMOVAL_RELEASE, MIN_RELEASE, MultiReleaseMode, ScanOptions, ScanReport, TargetHeader,
    TargetScanResult, TypeKind, UsageKind, validate_release_and_removal,
};
pub use scanner::Scanner;

use ristretto_classfile::{ClassAccessFlags, ClassFile};

/// List all deprecated Java SE APIs for the specified `release` (`8..=25`), optionally filtered
/// strictly to `forRemoval = true` APIs.
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] if `for_removal` is `true` for release `< 9`, or
/// [`Error::InvalidRelease`] if `release` is outside `8..=25`.
pub fn list_deprecated(release: u16, for_removal: bool) -> Result<Vec<DeprecatedEntry>> {
    let catalog = DeprecatedCatalog::for_release_filtered(release, for_removal)?;
    Ok(catalog.entries(for_removal).into_iter().cloned().collect())
}

/// Scan a single parsed [`ClassFile`] against the built-in Java SE catalog configured by
/// `options`.
///
/// # Errors
///
/// Returns [`Error::InvalidRelease`] or [`Error::InvalidOption`] if `options` is invalid, or
/// [`Error::ClassFile`] if required constant pool entries cannot be resolved.
pub fn scan_class_file(class_file: &ClassFile<'_>, options: &ScanOptions) -> Result<ScanReport> {
    options.validate()?;
    let catalog = DeprecatedCatalog::for_release(options.release)?;
    scan_class_file_with_catalog(class_file, &catalog, options)
}

/// Scan a single parsed [`ClassFile`] against a custom [`DeprecatedCatalog`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if required constant pool entries cannot be resolved.
pub fn scan_class_file_with_catalog(
    class_file: &ClassFile<'_>,
    catalog: &DeprecatedCatalog,
    options: &ScanOptions,
) -> Result<ScanReport> {
    let mut scanner = Scanner::new(catalog, options);
    scanner.resolver_mut().register_class_file(class_file)?;

    let mut classes_scanned = Vec::new();
    let mut class_usage_counts = Vec::new();
    let mut usages = Vec::new();
    if !class_file.access_flags.contains(ClassAccessFlags::MODULE) {
        let name = class_file.class_name()?.to_str_lossy().into_owned();
        let found = scanner.scan_class_file(class_file)?;
        classes_scanned.push(name);
        class_usage_counts.push(found.len());
        usages.extend(found);
    }
    let missing_classes = scanner.resolver().missing_classes().to_vec();

    Ok(ScanReport {
        targets: vec![TargetScanResult {
            header: TargetHeader::None,
            classes_scanned,
            class_usage_counts,
            usages,
            missing_classes,
        }],
    })
}

/// Parse and scan raw `.class` bytes against the built-in Java SE catalog configured by `options`.
///
/// # Errors
///
/// Returns [`Error::InvalidRelease`] or [`Error::InvalidOption`] if `options` is invalid, or
/// [`Error::ClassFile`] if `bytes` is not a valid class file.
pub fn scan_bytes(bytes: &[u8], options: &ScanOptions) -> Result<ScanReport> {
    let class_file = ClassFile::from_slice(bytes)?;
    scan_class_file(&class_file, options)
}

/// Parse and scan a batch of raw `.class` byte slices against the built-in Java SE catalog
/// configured by `options`.
///
/// All classes in `classes` are registered with the hierarchy resolver prior to scanning so
/// cross-class overrides and inherited member references resolve cleanly without filesystem I/O.
///
/// # Errors
///
/// Returns [`Error::InvalidRelease`] or [`Error::InvalidOption`] if `options` is invalid, or
/// [`Error::ClassFile`] if any `.class` slice fails to parse.
pub fn scan_classes(classes: &[&[u8]], options: &ScanOptions) -> Result<ScanReport> {
    options.validate()?;
    let catalog = DeprecatedCatalog::for_release(options.release)?;
    scan_classes_with_catalog(classes, &catalog, options)
}

/// Parse and scan a batch of raw `.class` byte slices against a custom [`DeprecatedCatalog`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if any `.class` slice fails to parse.
pub fn scan_classes_with_catalog(
    classes: &[&[u8]],
    catalog: &DeprecatedCatalog,
    options: &ScanOptions,
) -> Result<ScanReport> {
    let mut scanner = Scanner::new(catalog, options);
    let target = scanner.scan_class_bytes_batch(TargetHeader::None, classes)?;
    Ok(ScanReport {
        targets: vec![target],
    })
}
