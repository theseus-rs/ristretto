//! JAR archive validation (`--validate`) matching `OpenJDK` `jar --validate`.
//!
//! Validates:
//! - Duplicate central directory entries and duplicate local file headers
//! - Invalid entry names (leading `/`, `..`, backslashes, empty names)
//! - `META-INF/MANIFEST.MF` syntax
//! - Class file structural integrity and package/name correspondence
//! - Multi-Release JAR rules (`META-INF/versions/<N>/`, class file versions, public/protected API
//!   consistency across releases, identical duplicate classes, new public classes not in base)
//! - Modular JAR `module-info.class` consistency across base and versioned entries

use crate::error::Result;
use crate::manifest::{MANIFEST_ENTRY_NAME, Manifest};
use crate::module::{MODULE_INFO_ENTRY_NAME, find_module_attr, parse_module_class_file};
use ristretto_classfile::attributes::{Attribute, RequiresFlags};
use ristretto_classfile::{
    CLASS_FILE_MAJOR_VERSION_OFFSET, ClassAccessFlags, ClassFile, FieldAccessFlags, JAVA_9,
    MethodAccessFlags,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use zip::ZipArchive;

/// Severity level for a [`ValidationIssue`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidationSeverity {
    /// Informational warning that does not fail validation on its own.
    Warning,
    /// Validation failure causing `jar --validate` to return a non-zero exit code.
    Error,
}

/// A single diagnostic produced by [`validate_jar`] or [`validate_jar_bytes`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationIssue {
    /// Severity of the issue.
    pub severity: ValidationSeverity,
    /// Human-readable OpenJDK-style diagnostic message.
    pub message: String,
}

/// Aggregated result of validating a JAR archive.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ValidationReport {
    /// All warnings and errors collected during validation.
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    /// Return `true` if no [`ValidationSeverity::Error`] issues were recorded.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|issue| issue.severity == ValidationSeverity::Error)
    }

    /// Return all error messages in order.
    #[must_use]
    pub fn errors(&self) -> Vec<&str> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == ValidationSeverity::Error)
            .map(|issue| issue.message.as_str())
            .collect()
    }

    /// Return all warning messages in order.
    #[must_use]
    pub fn warnings(&self) -> Vec<&str> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == ValidationSeverity::Warning)
            .map(|issue| issue.message.as_str())
            .collect()
    }

    fn push_error(&mut self, message: impl Into<String>) {
        self.issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            message: message.into(),
        });
    }

    fn push_warning(&mut self, message: impl Into<String>) {
        self.issues.push(ValidationIssue {
            severity: ValidationSeverity::Warning,
            message: message.into(),
        });
    }
}

/// Validate a JAR file on disk.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not a readable ZIP archive.
pub fn validate_jar(path: &Path) -> Result<ValidationReport> {
    let bytes = fs::read(path)?;
    validate_jar_bytes(&bytes)
}

/// Validate raw JAR archive bytes according to `OpenJDK` `jar --validate` rules.
///
/// # Errors
///
/// Returns an error if `bytes` cannot be opened as a ZIP archive.
#[expect(
    clippy::too_many_lines,
    reason = "sequential JAR validation phases matching OpenJDK Validator"
)]
pub fn validate_jar_bytes(bytes: &[u8]) -> Result<ValidationReport> {
    let mut report = ValidationReport::default();

    // 1. Check duplicate central directory entries and duplicate local file headers directly on
    //    the raw ZIP structures before ZipArchive may deduplicate or reject them.
    let cd_counts = count_central_directory_headers(bytes);
    let lfh_counts = count_local_file_headers(bytes);
    let mut seen_dup_names: BTreeSet<&str> = BTreeSet::new();
    for (name, &count) in &cd_counts {
        if count > 1 {
            seen_dup_names.insert(name.as_str());
            report.push_error(format!(
                "Warning: There were {count} central directory entries found for {name}"
            ));
        }
        if let Some(&lcount) = lfh_counts.get(name)
            && lcount > 1
        {
            seen_dup_names.insert(name.as_str());
            report.push_error(format!(
                "Warning: There were {lcount} local file headers found for {name}"
            ));
        }
    }
    for (name, &lcount) in &lfh_counts {
        if lcount > 1 && !seen_dup_names.contains(name.as_str()) {
            report.push_error(format!(
                "Warning: There were {lcount} local file headers found for {name}"
            ));
        }
    }

    let mut archive = match ZipArchive::new(Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(err) => {
            if !report.is_valid() {
                return Ok(report);
            }
            return Err(err.into());
        }
    };

    // 2. Check entry names and read manifest, base entries, and versioned entries.
    let mut manifest: Option<Manifest> = None;
    let mut base_classes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut versioned_entries: BTreeMap<u16, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
    let mut base_module_info: Option<Vec<u8>> = None;
    let mut versioned_module_infos: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    let mut has_versions_dir = false;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.into_owned();

        if !is_valid_jar_entry_name(&name) {
            report.push_error(format!("Warning: entry name {name} is not valid"));
            continue;
        }

        if entry.is_dir() {
            if name.starts_with("META-INF/versions/") {
                has_versions_dir = true;
            }
            continue;
        }

        let mut content = Vec::new();
        entry.read_to_end(&mut content)?;

        if name.eq_ignore_ascii_case(MANIFEST_ENTRY_NAME) {
            match Manifest::from_bytes(&content) {
                Ok(parsed) => manifest = Some(parsed),
                Err(err) => report.push_error(format!("invalid manifest: {err}")),
            }
            continue;
        }

        if let Some(rest) = name.strip_prefix("META-INF/versions/") {
            has_versions_dir = true;
            let Some((ver_str, inner)) = rest.split_once('/') else {
                report.push_error(format!(
                    "entry: {name}, invalid versioned entry outside release directory"
                ));
                continue;
            };
            let Ok(ver) = ver_str.parse::<u16>() else {
                report.push_error(format!(
                    "entry: {name}, invalid release version directory '{ver_str}'"
                ));
                continue;
            };
            if inner.is_empty() {
                continue;
            }
            if inner == MODULE_INFO_ENTRY_NAME {
                versioned_module_infos.insert(ver, content);
            } else {
                versioned_entries
                    .entry(ver)
                    .or_default()
                    .insert(inner.to_string(), content);
            }
            continue;
        }

        if name == MODULE_INFO_ENTRY_NAME {
            base_module_info = Some(content);
        } else if !name.starts_with("META-INF/") && is_class_entry(&name) {
            base_classes.insert(name, content);
        }
    }

    // 3. Validate base module-info.class if present (and record exported packages for MR check).
    let mut base_module_snapshot: Option<ModuleApiSnapshot> = None;
    if let Some(mi_bytes) = &base_module_info {
        match parse_module_class_file(mi_bytes) {
            Ok(cf) => match ModuleApiSnapshot::from_class_file(&cf) {
                Ok(snap) => {
                    base_module_snapshot = Some(snap);
                }
                Err(err) => report.push_error(format!("invalid module-info.class: {err}")),
            },
            Err(err) => report.push_error(format!("invalid module-info.class: {err}")),
        }
    }

    // 4. Parse base classes and verify internal class name matches entry path.
    let mut base_api: BTreeMap<String, ClassApiSnapshot> = BTreeMap::new();
    for (entry_name, cls_bytes) in &base_classes {
        match ClassFile::from_slice(cls_bytes) {
            Ok(cf) => {
                if let Err(msg) = verify_class_path_matches(&cf, entry_name, entry_name) {
                    report.push_error(msg);
                    continue;
                }
                if let Ok(snap) = ClassApiSnapshot::from_class_file(&cf) {
                    base_api.insert(entry_name.clone(), snap);
                }
            }
            Err(err) => {
                report.push_error(format!("entry: {entry_name}, invalid class file: {err}"));
            }
        }
    }

    // 5. Validate versioned module-info.class entries.
    for (&ver, mi_bytes) in &versioned_module_infos {
        let full_name = format!("META-INF/versions/{ver}/{MODULE_INFO_ENTRY_NAME}");
        if ver < JAVA_9.java() {
            report.push_error(format!(
                "{full_name} has invalid target release {ver} (must be >= 9)"
            ));
            continue;
        }
        match parse_module_class_file(mi_bytes) {
            Ok(cf) => {
                let max_major = CLASS_FILE_MAJOR_VERSION_OFFSET.saturating_add(ver);
                if cf.version.major() > max_major {
                    report.push_error(format!(
                        "{full_name} has class file version {}, but class file version {max_major} or less is required to target release {ver} of the Java Platform",
                        cf.version.major()
                    ));
                    continue;
                }
                match ModuleApiSnapshot::from_class_file(&cf) {
                    Ok(versioned) => {
                        if let Some(base) = &base_module_snapshot {
                            versioned.check_against(base, &full_name, &mut report);
                        } else {
                            base_module_snapshot = Some(versioned);
                        }
                    }
                    Err(err) => report.push_error(format!(
                        "entry: {full_name}, invalid module-info.class: {err}"
                    )),
                }
            }
            Err(err) => {
                report.push_error(format!(
                    "entry: {full_name}, invalid module-info.class: {err}"
                ));
            }
        }
    }

    // 6. Validate versioned classes across releases.
    if has_versions_dir {
        let is_mr = manifest.as_ref().is_some_and(Manifest::is_multi_release);
        for (&ver, entries) in &versioned_entries {
            let max_major = CLASS_FILE_MAJOR_VERSION_OFFSET.saturating_add(ver);
            for (rel_path, cls_bytes) in entries {
                if !is_class_entry(rel_path) {
                    continue;
                }
                let full_name = format!("META-INF/versions/{ver}/{rel_path}");
                let cf = match ClassFile::from_slice(cls_bytes) {
                    Ok(cf) => cf,
                    Err(err) => {
                        report.push_error(format!("entry: {full_name}, invalid class file: {err}"));
                        continue;
                    }
                };

                if cf.version.major() > max_major {
                    report.push_error(format!(
                        "{full_name} has class file version {}, but class file version {max_major} or less is required to target release {ver} of the Java Platform",
                        cf.version.major()
                    ));
                    continue;
                }
                if ver < JAVA_9.java() {
                    report.push_error(format!(
                        "{full_name} has invalid target release {ver} (must be >= 9)"
                    ));
                    continue;
                }

                if let Err(msg) = verify_class_path_matches(&cf, rel_path, &full_name) {
                    report.push_error(msg);
                    continue;
                }

                // Compare against base entry if one exists.
                if let Some(base_bytes) = base_classes.get(rel_path) {
                    if base_bytes == cls_bytes {
                        report.push_warning(format!(
                            "Warning: entry {full_name} contains a class that\nis identical to an entry already in the jar"
                        ));
                    } else if is_mr
                        && let (Some(base_snap), Ok(ver_snap)) = (
                            base_api.get(rel_path),
                            ClassApiSnapshot::from_class_file(&cf),
                        )
                        && base_snap != &ver_snap
                    {
                        report.push_error(format!(
                            "entry: {full_name}, contains a class with different api from earlier version"
                        ));
                    }
                } else if is_mr && cf.access_flags.contains(ClassAccessFlags::PUBLIC) {
                    // New public class in versioned directory without a base counterpart.
                    let is_concealed = base_module_snapshot.as_ref().is_some_and(|module| {
                        let pkg = rel_path
                            .rsplit_once('/')
                            .map_or("", |(dir, _)| dir)
                            .replace('/', ".");
                        module.concealed_packages.contains(&pkg)
                    });
                    if is_concealed {
                        report.push_warning(format!(
                            "Warning: entry {full_name} is a public class\nin a concealed package, placing this jar on the class path will result\nin incompatible public interfaces"
                        ));
                    } else {
                        report.push_error(format!(
                            "entry: {full_name}, contains a new public class not found in base entries"
                        ));
                    }
                }
            }
        }
    }

    Ok(report)
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "JVM class files in JAR archives always use lowercase .class"
)]
fn is_class_entry(name: &str) -> bool {
    name.ends_with(".class")
}

/// Return `true` if `name` is a valid, safe JAR archive entry name.
#[must_use]
pub fn is_valid_jar_entry_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    let trimmed = name.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    // Reject Windows drive letter prefixes such as `C:foo`.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
    {
        return false;
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
    }
    true
}

/// Scan ZIP central directory headers (`PK\x01\x02`) via the End of Central Directory record
/// (`PK\x05\x06`) to count occurrences of each entry name, matching `OpenJDK`
/// `Validator.checkDuplicateEntries`.
fn count_central_directory_headers(bytes: &[u8]) -> BTreeMap<String, usize> {
    const EOCD_SIG: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
    const CD_SIG: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
    let mut counts = BTreeMap::new();
    if bytes.len() < 22 {
        return counts;
    }

    let min_eocd = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut pos = bytes.len() - 22;
    loop {
        if bytes.get(pos..pos + 4) == Some(EOCD_SIG.as_slice()) {
            eocd_pos = Some(pos);
            break;
        }
        if pos == min_eocd {
            break;
        }
        pos -= 1;
    }
    let Some(eocd) = eocd_pos else {
        return counts;
    };

    let cd_size = u32::from_le_bytes([
        bytes.get(eocd + 12).copied().unwrap_or(0),
        bytes.get(eocd + 13).copied().unwrap_or(0),
        bytes.get(eocd + 14).copied().unwrap_or(0),
        bytes.get(eocd + 15).copied().unwrap_or(0),
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes.get(eocd + 16).copied().unwrap_or(0),
        bytes.get(eocd + 17).copied().unwrap_or(0),
        bytes.get(eocd + 18).copied().unwrap_or(0),
        bytes.get(eocd + 19).copied().unwrap_or(0),
    ]) as usize;
    let cd_end = cd_offset.saturating_add(cd_size).min(bytes.len());

    let mut offset = cd_offset;
    while let Some(header_end) = offset.checked_add(46)
        && header_end <= cd_end
    {
        let Some(hdr) = bytes.get(offset..header_end) else {
            break;
        };
        if hdr.get(0..4) != Some(CD_SIG.as_slice()) {
            break;
        }
        let name_len = usize::from(u16::from_le_bytes([
            hdr.get(28).copied().unwrap_or(0),
            hdr.get(29).copied().unwrap_or(0),
        ]));
        let extra_len = usize::from(u16::from_le_bytes([
            hdr.get(30).copied().unwrap_or(0),
            hdr.get(31).copied().unwrap_or(0),
        ]));
        let comment_len = usize::from(u16::from_le_bytes([
            hdr.get(32).copied().unwrap_or(0),
            hdr.get(33).copied().unwrap_or(0),
        ]));
        let name_start = header_end;
        let Some(name_end) = name_start.checked_add(name_len) else {
            break;
        };
        let Some(name_bytes) = bytes.get(name_start..name_end) else {
            break;
        };
        if let Ok(name) = std::str::from_utf8(name_bytes) {
            *counts.entry(name.to_string()).or_insert(0) += 1;
        }
        let Some(next_offset) = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
        else {
            break;
        };
        offset = next_offset;
    }

    counts
}

/// Scan ZIP local file headers directly (`PK\x03\x04`) to count occurrences of each entry name,
/// matching `OpenJDK` `Validator.checkDuplicateEntries`.
fn count_local_file_headers(bytes: &[u8]) -> BTreeMap<String, usize> {
    const LFH_SIG: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
    let mut counts = BTreeMap::new();
    let mut offset = 0usize;

    while let Some(header_end) = offset.checked_add(30)
        && let Some(header) = bytes.get(offset..header_end)
    {
        if header.get(0..4) != Some(LFH_SIG.as_slice()) {
            break;
        }
        let flags = u16::from_le_bytes([
            header.get(6).copied().unwrap_or(0),
            header.get(7).copied().unwrap_or(0),
        ]);
        let compressed_size = u32::from_le_bytes([
            header.get(18).copied().unwrap_or(0),
            header.get(19).copied().unwrap_or(0),
            header.get(20).copied().unwrap_or(0),
            header.get(21).copied().unwrap_or(0),
        ]) as usize;
        let name_len = usize::from(u16::from_le_bytes([
            header.get(26).copied().unwrap_or(0),
            header.get(27).copied().unwrap_or(0),
        ]));
        let extra_len = usize::from(u16::from_le_bytes([
            header.get(28).copied().unwrap_or(0),
            header.get(29).copied().unwrap_or(0),
        ]));

        let name_start = header_end;
        let Some(name_end) = name_start.checked_add(name_len) else {
            break;
        };
        let Some(name_bytes) = bytes.get(name_start..name_end) else {
            break;
        };
        if let Ok(name) = std::str::from_utf8(name_bytes) {
            *counts.entry(name.to_string()).or_insert(0) += 1;
        }

        let Some(data_start) = name_end.checked_add(extra_len) else {
            break;
        };
        if (flags & 0x0008) != 0 {
            // Data descriptor present: scan forward for next ZIP header signature.
            let Some(next) = find_next_zip_signature(bytes, data_start) else {
                break;
            };
            offset = next;
        } else {
            let Some(next) = data_start.checked_add(compressed_size) else {
                break;
            };
            offset = next;
        }
    }

    counts
}

fn find_next_zip_signature(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    while let Some(end) = pos.checked_add(4)
        && let Some(window) = bytes.get(pos..end)
    {
        if window == [0x50, 0x4B, 0x03, 0x04] || window == [0x50, 0x4B, 0x01, 0x02] {
            return Some(pos);
        }
        pos += 1;
    }
    None
}

fn verify_class_path_matches(
    cf: &ClassFile<'_>,
    rel_entry_path: &str,
    display_entry_name: &str,
) -> std::result::Result<(), String> {
    let expected_internal = rel_entry_path
        .strip_suffix(".class")
        .unwrap_or(rel_entry_path);
    let actual_internal = cf
        .class_name()
        .map_err(|err| format!("entry: {display_entry_name}, invalid class name: {err}"))?
        .to_str_lossy();
    if actual_internal != expected_internal {
        return Err(format!(
            "entry: {display_entry_name}, class name {actual_internal} does not match path {expected_internal}"
        ));
    }
    Ok(())
}

/// Public/protected API fingerprint of a class file for multi-release JAR validation.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ClassApiSnapshot {
    api_flags: u16,
    super_class: Option<String>,
    interfaces: BTreeSet<String>,
    fields: BTreeSet<(String, String, u16)>,
    methods: BTreeSet<MethodApi>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct MethodApi {
    name: String,
    descriptor: String,
    flags: u16,
    exceptions: BTreeSet<String>,
}

impl ClassApiSnapshot {
    fn from_class_file(cf: &ClassFile<'_>) -> Result<Self> {
        let cp = &cf.constant_pool;
        let api_flag_mask = ClassAccessFlags::PUBLIC
            | ClassAccessFlags::FINAL
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT
            | ClassAccessFlags::ANNOTATION
            | ClassAccessFlags::ENUM;
        let api_flags = (cf.access_flags & api_flag_mask).bits();

        let super_class = if cf.super_class == 0 {
            None
        } else {
            Some(cp.try_get_class(cf.super_class)?.to_string())
        };

        let mut interfaces = BTreeSet::new();
        for &iface_idx in &cf.interfaces {
            interfaces.insert(cp.try_get_class(iface_idx)?.to_string());
        }

        let field_vis_mask = FieldAccessFlags::PUBLIC | FieldAccessFlags::PROTECTED;
        let mut fields = BTreeSet::new();
        for field in &cf.fields {
            if field.access_flags.intersects(field_vis_mask) {
                let name = cp.try_get_utf8(field.name_index)?.to_string();
                let desc = cp.try_get_utf8(field.descriptor_index)?.to_string();
                fields.insert((name, desc, field.access_flags.bits()));
            }
        }

        let method_vis_mask = MethodAccessFlags::PUBLIC | MethodAccessFlags::PROTECTED;
        let mut methods = BTreeSet::new();
        for method in &cf.methods {
            if method.access_flags.intersects(method_vis_mask) {
                let name = cp.try_get_utf8(method.name_index)?.to_string();
                let descriptor = cp.try_get_utf8(method.descriptor_index)?.to_string();
                let mut exceptions = BTreeSet::new();
                for attribute in &method.attributes {
                    if let Attribute::Exceptions {
                        exception_indexes, ..
                    } = attribute
                    {
                        for &index in exception_indexes {
                            exceptions.insert(cp.try_get_class(index)?.to_string());
                        }
                    }
                }
                methods.insert(MethodApi {
                    name,
                    descriptor,
                    flags: method.access_flags.bits(),
                    exceptions,
                });
            }
        }

        Ok(Self {
            api_flags,
            super_class,
            interfaces,
            fields,
            methods,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ModuleApiSnapshot {
    name: String,
    requires: BTreeMap<String, (RequiresFlags, Option<String>)>,
    exports: BTreeMap<String, BTreeSet<String>>,
    opens: BTreeMap<String, BTreeSet<String>>,
    provides: BTreeMap<String, BTreeSet<String>>,
    concealed_packages: BTreeSet<String>,
}

impl ModuleApiSnapshot {
    fn from_class_file(cf: &ClassFile<'_>) -> Result<Self> {
        let cp = &cf.constant_pool;
        let module = find_module_attr(cf).ok_or_else(|| {
            crate::error::Error::InvalidModule("missing Module attribute".to_string())
        })?;
        let name = cp.try_get_module(module.module_name_index)?.to_string();
        let mut requires = BTreeMap::new();
        for dependency in &module.requires {
            let version = (dependency.version_index != 0)
                .then(|| {
                    cp.try_get_utf8(dependency.version_index)
                        .map(ToString::to_string)
                })
                .transpose()?;
            requires.insert(
                cp.try_get_module(dependency.index)?.to_string(),
                (dependency.flags, version),
            );
        }

        let mut exports = BTreeMap::new();
        for exp in &module.exports {
            let pkg = cp.try_get_package(exp.index)?.to_string().replace('/', ".");
            let mut targets = BTreeSet::new();
            for &t in &exp.to_index {
                targets.insert(cp.try_get_module(t)?.to_string());
            }
            exports.insert(pkg, targets);
        }

        let mut opens = BTreeMap::new();
        for op in &module.opens {
            let pkg = cp.try_get_package(op.index)?.to_string().replace('/', ".");
            let mut targets = BTreeSet::new();
            for &t in &op.to_index {
                targets.insert(cp.try_get_module(t)?.to_string());
            }
            opens.insert(pkg, targets);
        }

        let mut concealed_packages = BTreeSet::new();
        for attribute in &cf.attributes {
            match attribute {
                Attribute::ModulePackages {
                    package_indexes, ..
                } => {
                    for &index in package_indexes {
                        concealed_packages
                            .insert(cp.try_get_package(index)?.to_string().replace('/', "."));
                    }
                }
                Attribute::ModuleMainClass {
                    main_class_index, ..
                } => {
                    if let Some((pkg, _)) = cp
                        .try_get_class(*main_class_index)?
                        .to_string()
                        .rsplit_once('/')
                    {
                        concealed_packages.insert(pkg.replace('/', "."));
                    }
                }
                _ => {}
            }
        }
        let mut provides = BTreeMap::new();
        for prov in &module.provides {
            let service = cp.try_get_class(prov.index)?.to_string();
            let mut impls = BTreeSet::new();
            for &w in &prov.with_index {
                let implementation = cp.try_get_class(w)?.to_string();
                if let Some((pkg, _)) = implementation.rsplit_once('/') {
                    concealed_packages.insert(pkg.replace('/', "."));
                }
                impls.insert(implementation);
            }
            provides.insert(service, impls);
        }

        concealed_packages.retain(|pkg| !exports.contains_key(pkg) && !opens.contains_key(pkg));
        Ok(Self {
            name,
            requires,
            exports,
            opens,
            provides,
            concealed_packages,
        })
    }

    fn check_against(&self, base: &Self, entry: &str, report: &mut ValidationReport) {
        if self.name != base.name {
            report.push_error(format!(
                "entry: {entry}, module name {} differs from base module {}",
                self.name, base.name
            ));
        }
        if self.exports != base.exports
            || self.opens != base.opens
            || self.provides != base.provides
        {
            report.push_error(format!("entry: {entry}, contains a module descriptor with different api from earlier version"));
        }
        // A versioned descriptor may vary its uses and non-transitive platform dependencies.
        let platform_module = |name: &str| name.starts_with("java.") || name.starts_with("jdk.");
        for (name, requirement) in &self.requires {
            if base.requires.get(name) != Some(requirement)
                && (requirement.0.contains(RequiresFlags::TRANSITIVE) || !platform_module(name))
            {
                report.push_error(format!(
                    "entry: {entry}, adds disallowed requirement {name}"
                ));
            }
        }
        for (name, requirement) in &base.requires {
            if self.requires.get(name) != Some(requirement) && !platform_module(name) {
                report.push_error(format!("entry: {entry}, drops requirement {name}"));
            }
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert validation diagnostics"
)]
mod tests {
    use super::*;
    use ristretto_classfile::{
        BaseType, ConstantPool, Field, FieldType, JAVA_11, JAVA_21, Method, Version,
    };
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn synthetic_class(
        internal_name: &str,
        version: Version,
        flags: ClassAccessFlags,
        method_desc: &str,
    ) -> Result<Vec<u8>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(internal_name)?;
        let super_class = cp.add_class("java/lang/Object")?;
        let m_name = cp.add_utf8("value")?;
        let m_desc = cp.add_utf8(method_desc)?;
        let f_name = cp.add_utf8("count")?;
        let f_desc = cp.add_utf8("I")?;
        let cf = ClassFile {
            version,
            constant_pool: cp,
            access_flags: flags,
            this_class,
            super_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![],
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    fn raw_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            for (name, data) in entries {
                zip.start_file(*name, opts)?;
                zip.write_all(data)?;
            }
            zip.finish()?;
        }
        Ok(cursor.into_inner())
    }

    #[test]
    fn validation_reports_misplaced_classes_and_release_directories_together() -> Result<()> {
        let class = synthetic_class(
            "p/Entry",
            ristretto_classfile::JAVA_8,
            ClassAccessFlags::PUBLIC,
            "()I",
        )?;
        let bytes = raw_zip(&[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n",
            ),
            ("p/Other.class", &class),
            ("module-info.class", &class),
            ("META-INF/versions/readme", b"notes"),
            ("META-INF/versions/latest/p/Entry.class", &class),
            ("META-INF/versions/8/p/Entry.class", &class),
            ("META-INF/versions/8/module-info.class", &class),
            ("META-INF/versions/11/module-info.class", &class),
            ("META-INF/versions/11/p/Other.class", &class),
        ])?;
        let report = validate_jar_bytes(&bytes)?;
        let errors = report.errors();
        for (entry, reason) in [
            ("p/Other.class", "does not match path"),
            ("invalid module-info.class", "ACC_MODULE"),
            ("META-INF/versions/readme", "outside release directory"),
            (
                "META-INF/versions/latest/p/Entry.class",
                "invalid release version directory",
            ),
            (
                "META-INF/versions/8/p/Entry.class",
                "invalid target release 8",
            ),
            (
                "META-INF/versions/8/module-info.class",
                "invalid target release 8",
            ),
            ("META-INF/versions/11/module-info.class", "ACC_MODULE"),
            ("META-INF/versions/11/p/Other.class", "does not match path"),
        ] {
            assert!(
                errors
                    .iter()
                    .any(|message| message.contains(entry) && message.contains(reason)),
                "missing {entry} ({reason}) in {errors:?}"
            );
        }
        assert_eq!(errors.len(), 8);
        Ok(())
    }

    #[test]
    fn test_validate_multi_release_api_consistency_and_errors() -> Result<()> {
        let base_foo = synthetic_class("com/mr/Foo", JAVA_11, ClassAccessFlags::PUBLIC, "()I")?;
        let v21_ok = synthetic_class("com/mr/Foo", JAVA_21, ClassAccessFlags::PUBLIC, "()I")?;
        let v21_bad_api = synthetic_class(
            "com/mr/Foo",
            JAVA_21,
            ClassAccessFlags::PUBLIC,
            "()Ljava/lang/String;",
        )?;
        let v21_new_public =
            synthetic_class("com/mr/Extra", JAVA_21, ClassAccessFlags::PUBLIC, "()I")?;
        let mr_manifest = b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n";

        // Valid multi-release JAR
        let ok_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", mr_manifest),
            ("com/mr/Foo.class", &base_foo),
            ("META-INF/versions/21/com/mr/Foo.class", &v21_ok),
        ])?;
        let ok_report = validate_jar_bytes(&ok_jar)?;
        assert!(ok_report.is_valid(), "{:?}", ok_report.issues);

        // API mismatch across releases -> Error
        let bad_api_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", mr_manifest),
            ("com/mr/Foo.class", &base_foo),
            ("META-INF/versions/21/com/mr/Foo.class", &v21_bad_api),
        ])?;
        let bad_api_report = validate_jar_bytes(&bad_api_jar)?;
        assert!(!bad_api_report.is_valid());
        assert!(
            bad_api_report
                .errors()
                .iter()
                .any(|m| m.contains("different api from earlier version"))
        );

        // New public class in versioned dir not in base -> Error
        let new_pub_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", mr_manifest),
            ("com/mr/Foo.class", &base_foo),
            ("META-INF/versions/21/com/mr/Extra.class", &v21_new_public),
        ])?;
        let new_pub_report = validate_jar_bytes(&new_pub_jar)?;
        assert!(!new_pub_report.is_valid());
        assert!(
            new_pub_report
                .errors()
                .iter()
                .any(|m| m.contains("new public class not found in base entries"))
        );

        // Classfile version too high for release 11 -> Error
        let bad_ver_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", mr_manifest),
            ("com/mr/Foo.class", &base_foo),
            ("META-INF/versions/11/com/mr/Foo.class", &v21_ok),
        ])?;
        let bad_ver_report = validate_jar_bytes(&bad_ver_jar)?;
        assert!(!bad_ver_report.is_valid());
        assert!(
            bad_ver_report
                .errors()
                .iter()
                .any(|m| m.contains("has class file version 65"))
        );

        // Identical class produces a Warning (still valid)
        let dup_cls_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", mr_manifest),
            ("com/mr/Foo.class", &base_foo),
            ("META-INF/versions/21/com/mr/Foo.class", &base_foo),
        ])?;
        let dup_cls_report = validate_jar_bytes(&dup_cls_jar)?;
        assert!(dup_cls_report.is_valid());
        assert!(
            dup_cls_report
                .warnings()
                .iter()
                .any(|m| m.contains("identical to an entry already in the jar"))
        );

        // Invalid entry name (`..`) -> Error
        let bad_name_jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n\r\n"),
            ("../evil.txt", b"nope"),
        ])?;
        let bad_name_report = validate_jar_bytes(&bad_name_jar)?;
        assert!(!bad_name_report.is_valid());
        assert!(
            bad_name_report
                .errors()
                .iter()
                .any(|m| m.contains("entry name ../evil.txt is not valid"))
        );

        Ok(())
    }

    #[test]
    fn zip_header_scanners_handle_max_offsets_without_overflow() {
        // Local file header claiming compressed_size = u32::MAX must not overflow on 32-bit targets.
        let mut lfh = Vec::with_capacity(32);
        lfh.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        lfh.extend_from_slice(&[0u8; 14]);
        lfh.extend_from_slice(&u32::MAX.to_le_bytes()); // compressed_size
        lfh.extend_from_slice(&[0u8; 4]);
        lfh.extend_from_slice(&1u16.to_le_bytes()); // name_len
        lfh.extend_from_slice(&[0u8; 2]); // extra_len
        lfh.push(b'a');
        assert_eq!(count_local_file_headers(&lfh).get("a"), Some(&1));

        // EOCD claiming cd_offset = u32::MAX and cd_size = u32::MAX must not overflow.
        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        eocd.extend_from_slice(&[0u8; 8]);
        eocd.extend_from_slice(&u32::MAX.to_le_bytes()); // cd_size
        eocd.extend_from_slice(&u32::MAX.to_le_bytes()); // cd_offset
        eocd.extend_from_slice(&[0u8; 2]);
        assert_eq!(count_central_directory_headers(&eocd), BTreeMap::new());
    }

    fn build_lfh(name: &[u8], flags: u16, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        out.extend_from_slice(&20u16.to_le_bytes()); // version
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // method
        out.extend_from_slice(&[0u8; 8]); // time, date, crc
        let len = u32::try_from(data.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_le_bytes()); // comp
        out.extend_from_slice(&len.to_le_bytes()); // uncomp
        let nlen = u16::try_from(name.len()).unwrap_or(0);
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn test_validate_duplicate_lfh_only_and_corrupt_zip() -> Result<()> {
        // 1. Valid ZIP where only the local file headers have a duplicate name (`a.txt` twice),
        //    while central directory still has `a.txt` and `b.txt`.
        let mut raw = raw_zip(&[("a.txt", b"1"), ("b.txt", b"2")])?;
        // Replace only the FIRST occurrence of "b.txt" (which is in the LFH, not CD).
        if let Some(pos) = raw.windows(5).position(|w| w == b"b.txt")
            && let Some(slot) = raw.get_mut(pos..pos + 5)
        {
            slot.copy_from_slice(b"a.txt");
        }
        let report = validate_jar_bytes(&raw)?;
        assert!(!report.is_valid());
        assert!(
            report
                .errors()
                .iter()
                .any(|m| m.contains("2 local file headers found for a.txt"))
        );

        // 2. Duplicate LFH in truncated non-ZIP bytes -> ZipArchive fails, returns Ok(report).
        let mut dup_non_zip = build_lfh(b"x.txt", 0, b"1");
        dup_non_zip.extend_from_slice(&build_lfh(b"x.txt", 0, b"2"));
        let partial_report = validate_jar_bytes(&dup_non_zip)?;
        assert!(!partial_report.is_valid());

        // 3. Pure non-ZIP bytes -> returns Err.
        assert!(validate_jar_bytes(b"not a zip archive").is_err());
        Ok(())
    }

    fn build_simple_module_bytes(version: Version, module_name: Option<&str>) -> Result<Vec<u8>> {
        use ristretto_classfile::attributes::{ModuleAccessFlags, ModuleAttribute};

        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info")?;
        let mod_idx = match module_name {
            Some(name) => cp.add_module(name)?,
            None => 999,
        };
        let attr_name = cp.add_utf8("Module")?;
        let cf = ClassFile {
            version,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![Attribute::Module {
                name_index: attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_idx,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires: vec![],
                    exports: vec![],
                    opens: vec![],
                    uses: vec![],
                    provides: vec![],
                }),
            }],
            ..ClassFile::default()
        };
        let mut out = Vec::new();
        cf.to_bytes(&mut out)?;
        Ok(out)
    }

    #[test]
    fn test_validate_invalid_manifest_classes_and_versioned_modules() -> Result<()> {
        let bad_mod_bytes = build_simple_module_bytes(JAVA_11, None)?;
        let v21_mod_bytes = build_simple_module_bytes(JAVA_21, Some("demo"))?;

        // Class with invalid super_class index (passes path check, fails ClassApiSnapshot).
        let bad_super_bytes = {
            let mut cp = ConstantPool::default();
            let this_class = cp.add_class("p/BadSuper")?;
            let cf = ClassFile {
                version: JAVA_11,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class,
                super_class: 999,
                ..ClassFile::default()
            };
            let mut out = Vec::new();
            cf.to_bytes(&mut out)?;
            out
        };

        // Class with invalid this_class index (fails verify_class_path_matches).
        let bad_this_bytes = {
            let cf = ClassFile {
                version: JAVA_11,
                constant_pool: ConstantPool::default(),
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: 999,
                ..ClassFile::default()
            };
            let mut out = Vec::new();
            cf.to_bytes(&mut out)?;
            out
        };

        let jar = raw_zip(&[
            ("META-INF/MANIFEST.MF", b"Bad Header!: invalid\n"),
            ("module-info.class", &bad_mod_bytes),
            ("p/Corrupt.class", b"not-a-class"),
            ("p/BadSuper.class", &bad_super_bytes),
            ("p/BadThis.class", &bad_this_bytes),
            ("META-INF/versions/11/module-info.class", &v21_mod_bytes),
            ("META-INF/versions/17/module-info.class", &bad_mod_bytes),
            ("META-INF/versions/11/config.properties", b"k=v"),
            ("META-INF/versions/11/p/Corrupt.class", b"not-a-class"),
        ])?;

        let report = validate_jar_bytes(&jar)?;
        let errors = report.errors();
        for expected in [
            "invalid manifest",
            "invalid module-info.class",
            "p/Corrupt.class, invalid class file",
            "p/BadThis.class, invalid class name",
            "META-INF/versions/11/module-info.class has class file version 65",
            "META-INF/versions/17/module-info.class, invalid module-info.class",
            "META-INF/versions/11/p/Corrupt.class, invalid class file",
        ] {
            assert!(
                errors.iter().any(|m| m.contains(expected)),
                "missing {expected} in {errors:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_entry_name_validation_and_raw_zip_scanners() {
        assert!(!is_valid_jar_entry_name(""));
        assert!(!is_valid_jar_entry_name("/abs/path"));
        assert!(!is_valid_jar_entry_name("a\\b.txt"));
        assert!(!is_valid_jar_entry_name("a\0b.txt"));
        assert!(!is_valid_jar_entry_name("C:foo.txt"));
        assert!(is_valid_jar_entry_name("com/example/App.class"));

        // count_central_directory_headers edge cases:
        assert_eq!(count_central_directory_headers(b"short"), BTreeMap::new());
        assert_eq!(count_central_directory_headers(&[0u8; 30]), BTreeMap::new());

        // EOCD pointing to non-CD signature.
        let mut bad_cd_sig = vec![0u8; 50];
        let mut eocd = Vec::new();
        eocd.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        eocd.extend_from_slice(&[0u8; 8]);
        eocd.extend_from_slice(&46u32.to_le_bytes()); // cd_size
        eocd.extend_from_slice(&0u32.to_le_bytes()); // cd_offset
        eocd.extend_from_slice(&[0u8; 2]);
        bad_cd_sig.extend_from_slice(&eocd);
        // Trailing archive comment forces EOCD scan loop to decrement pos.
        bad_cd_sig.extend_from_slice(b"comment");
        assert_eq!(
            count_central_directory_headers(&bad_cd_sig),
            BTreeMap::new()
        );

        // CD entry with truncated name.
        let mut trunc_cd = Vec::new();
        trunc_cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        trunc_cd.extend_from_slice(&[0u8; 24]);
        trunc_cd.extend_from_slice(&100u16.to_le_bytes()); // name_len = 100 > remaining
        trunc_cd.extend_from_slice(&[0u8; 16]);
        let cd_len = u32::try_from(trunc_cd.len()).unwrap_or(0);
        trunc_cd.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        trunc_cd.extend_from_slice(&[0u8; 8]);
        trunc_cd.extend_from_slice(&cd_len.to_le_bytes());
        trunc_cd.extend_from_slice(&0u32.to_le_bytes());
        trunc_cd.extend_from_slice(&[0u8; 2]);
        assert_eq!(count_central_directory_headers(&trunc_cd), BTreeMap::new());

        // CD entry with non-UTF-8 name.
        let mut non_utf8_cd = Vec::new();
        non_utf8_cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        non_utf8_cd.extend_from_slice(&[0u8; 24]);
        non_utf8_cd.extend_from_slice(&2u16.to_le_bytes());
        non_utf8_cd.extend_from_slice(&[0u8; 16]);
        non_utf8_cd.extend_from_slice(&[0xFF, 0xFE]);
        let non_utf8_len = u32::try_from(non_utf8_cd.len()).unwrap_or(0);
        non_utf8_cd.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        non_utf8_cd.extend_from_slice(&[0u8; 8]);
        non_utf8_cd.extend_from_slice(&non_utf8_len.to_le_bytes());
        non_utf8_cd.extend_from_slice(&0u32.to_le_bytes());
        non_utf8_cd.extend_from_slice(&[0u8; 2]);
        assert_eq!(
            count_central_directory_headers(&non_utf8_cd),
            BTreeMap::new()
        );

        // count_local_file_headers edge cases: truncated name, non-UTF-8 name, data-descriptor EOF.
        let mut trunc_lfh = Vec::new();
        trunc_lfh.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        trunc_lfh.extend_from_slice(&[0u8; 22]);
        trunc_lfh.extend_from_slice(&50u16.to_le_bytes());
        trunc_lfh.extend_from_slice(&[0u8; 2]);
        assert_eq!(count_local_file_headers(&trunc_lfh), BTreeMap::new());

        let non_utf8_lfh = build_lfh(&[0xFF, 0xFE], 0, b"");
        assert_eq!(count_local_file_headers(&non_utf8_lfh), BTreeMap::new());

        let dd_eof = build_lfh(b"streamed.txt", 0x0008, b"payload_no_sig");
        assert_eq!(
            count_local_file_headers(&dd_eof).get("streamed.txt"),
            Some(&1)
        );
    }

    fn build_rich_module_bytes(
        name: &str,
        export_pkg: Option<&str>,
        main_cls: &str,
        impl_cls: &str,
    ) -> Result<Vec<u8>> {
        use ristretto_classfile::attributes::{
            Exports, ExportsFlags, ModuleAccessFlags, ModuleAttribute, Provides, Requires,
        };

        let mut mcp = ConstantPool::default();
        let tc = mcp.add_class("module-info")?;
        let m_idx = mcp.add_module(name)?;
        let req_mod = mcp.add_module("java.base")?;
        let req_ver = mcp.add_utf8("25")?;
        let svc = mcp.add_class("java/lang/Runnable")?;
        let imp = mcp.add_class(impl_cls)?;
        let main_idx = mcp.add_class(main_cls)?;
        let mod_attr_name = mcp.add_utf8("Module")?;
        let main_attr_name = mcp.add_utf8("ModuleMainClass")?;
        let mut exports = Vec::new();
        if let Some(pkg) = export_pkg {
            let p_idx = mcp.add_package(pkg)?;
            exports.push(Exports {
                index: p_idx,
                flags: ExportsFlags::empty(),
                to_index: vec![],
            });
        }
        let cf = ClassFile {
            version: JAVA_11,
            constant_pool: mcp,
            access_flags: ClassAccessFlags::MODULE,
            this_class: tc,
            attributes: vec![
                Attribute::Module {
                    name_index: mod_attr_name,
                    module: Box::new(ModuleAttribute {
                        module_name_index: m_idx,
                        flags: ModuleAccessFlags::empty(),
                        version_index: 0,
                        requires: vec![Requires {
                            index: req_mod,
                            flags: RequiresFlags::MANDATED,
                            version_index: req_ver,
                        }],
                        exports,
                        opens: vec![],
                        uses: vec![],
                        provides: vec![Provides {
                            index: svc,
                            with_index: vec![imp],
                        }],
                    }),
                },
                Attribute::ModuleMainClass {
                    name_index: main_attr_name,
                    main_class_index: main_idx,
                },
            ],
            ..ClassFile::default()
        };
        let mut out = Vec::new();
        cf.to_bytes(&mut out)?;
        Ok(out)
    }

    #[test]
    fn test_class_and_module_snapshots_and_versioned_mismatches() -> Result<()> {
        // Class with super_class == 0, private field, private method, and an interface.
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("java/lang/Object")?;
        let iface = cp.add_class("java/io/Serializable")?;
        let f_name = cp.add_utf8("secret")?;
        let f_desc = cp.add_utf8("I")?;
        let m_name = cp.add_utf8("helper")?;
        let m_desc = cp.add_utf8("()V")?;
        let obj_cf = ClassFile {
            version: JAVA_11,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            super_class: 0,
            interfaces: vec![iface],
            fields: vec![Field {
                access_flags: FieldAccessFlags::PRIVATE,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::PRIVATE,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![],
            }],
            ..ClassFile::default()
        };
        let snap = ClassApiSnapshot::from_class_file(&obj_cf)?;
        assert_eq!(snap.super_class, None);
        assert!(snap.fields.is_empty());
        assert!(snap.methods.is_empty());

        // ModuleApiSnapshot fails when Module attribute is missing.
        assert!(ModuleApiSnapshot::from_class_file(&obj_cf).is_err());

        let base_mod =
            build_rich_module_bytes("mod.one", Some("com/api"), "com/priv/Main", "DefaultImpl")?;
        let diff_mod =
            build_rich_module_bytes("mod.two", Some("com/other"), "RootMain", "com/impl/SvcImpl")?;

        let jar = raw_zip(&[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n",
            ),
            ("module-info.class", &base_mod),
            ("META-INF/versions/17/module-info.class", &diff_mod),
        ])?;
        let report = validate_jar_bytes(&jar)?;
        assert!(!report.is_valid());
        assert!(
            report
                .errors()
                .iter()
                .any(|m| m.contains("module name mod.two differs from base module mod.one"))
        );
        assert!(
            report
                .errors()
                .iter()
                .any(|m| m.contains("module descriptor with different api"))
        );
        Ok(())
    }
}
