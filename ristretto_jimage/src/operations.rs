//! High-level `jimage` library operations (`info`, `list`, `extract`, and `verify`).

use crate::header::Header;
use crate::{Error, Image, Result};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Column width for the `Offset` column in `jimage list --verbose`.
const OFFSET_WIDTH: usize = 12;
/// Column width for the `Size` column in `jimage list --verbose`.
const SIZE_WIDTH: usize = 10;
/// Column width for the `Compressed` column in `jimage list --verbose`.
const COMPRESSED_WIDTH: usize = 10;

/// Returns `true` if `path` is an internal `JImage` tree metadata resource (`/modules...` or
/// `/packages...`), matching `OpenJDK` `ImageResourcesTree.isTreeInfoResource`.
#[must_use]
pub fn is_tree_info_resource(path: &str) -> bool {
    path.starts_with("/packages") || path.starts_with("/modules")
}

/// Detailed header metadata for a `JImage` file, matching `OpenJDK` `jimage info`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageInfo {
    major_version: u16,
    minor_version: u16,
    flags: u32,
    resource_count: usize,
    table_length: usize,
    offsets_size: usize,
    redirects_size: usize,
    locations_size: usize,
    strings_size: usize,
    index_size: usize,
}

impl ImageInfo {
    pub(crate) fn from_header(header: &Header) -> Self {
        Self {
            major_version: header.major_version(),
            minor_version: header.minor_version(),
            flags: header.flags(),
            resource_count: header.resources_count(),
            table_length: header.table_length(),
            offsets_size: header.attribute_offsets_size(),
            redirects_size: header.redirect_size(),
            locations_size: header.locations_size(),
            strings_size: header.strings_size(),
            index_size: header.data_offset(),
        }
    }

    /// Returns the `JImage` format major version.
    #[must_use]
    pub fn major_version(&self) -> u16 {
        self.major_version
    }

    /// Returns the `JImage` format minor version.
    #[must_use]
    pub fn minor_version(&self) -> u16 {
        self.minor_version
    }

    /// Returns the `JImage` header flags.
    #[must_use]
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// Returns the number of resources stored in the image.
    #[must_use]
    pub fn resource_count(&self) -> usize {
        self.resource_count
    }

    /// Returns the number of slots in the hash redirect / offsets tables.
    #[must_use]
    pub fn table_length(&self) -> usize {
        self.table_length
    }

    /// Returns the byte size of the attribute offsets table.
    #[must_use]
    pub fn offsets_size(&self) -> usize {
        self.offsets_size
    }

    /// Returns the byte size of the redirect hash table.
    #[must_use]
    pub fn redirects_size(&self) -> usize {
        self.redirects_size
    }

    /// Returns the byte size of the locations (attribute data) section.
    #[must_use]
    pub fn locations_size(&self) -> usize {
        self.locations_size
    }

    /// Returns the byte size of the strings table section.
    #[must_use]
    pub fn strings_size(&self) -> usize {
        self.strings_size
    }

    /// Returns the total byte size of the index (header + tables + locations + strings).
    #[must_use]
    pub fn index_size(&self) -> usize {
        self.index_size
    }
}

impl fmt::Display for ImageInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, " Major Version:  {}", self.major_version)?;
        writeln!(f, " Minor Version:  {}", self.minor_version)?;
        writeln!(f, " Flags:          {:x}", self.flags)?;
        writeln!(f, " Resource Count: {}", self.resource_count)?;
        writeln!(f, " Table Length:   {}", self.table_length)?;
        writeln!(f, " Offsets Size:   {}", self.offsets_size)?;
        writeln!(f, " Redirects Size: {}", self.redirects_size)?;
        writeln!(f, " Locations Size: {}", self.locations_size)?;
        writeln!(f, " Strings Size:   {}", self.strings_size)?;
        write!(f, " Index Size:     {}", self.index_size)
    }
}

/// Metadata for a single resource entry returned by listing operations without loading resource
/// payload bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntryInfo {
    module: String,
    name: String,
    full_name: String,
    offset: usize,
    uncompressed_size: usize,
    compressed_size: usize,
    pub(crate) slot_index: usize,
}

impl EntryInfo {
    pub(crate) fn new(
        full_name: String,
        offset: usize,
        uncompressed_size: usize,
        compressed_size: usize,
        slot_index: usize,
    ) -> Self {
        let (module, name) = split_module_and_name(&full_name);
        Self {
            module,
            name,
            full_name,
            offset,
            uncompressed_size,
            compressed_size,
            slot_index,
        }
    }

    /// Returns the module name (or `"<unknown>"` if the path has no module prefix).
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Returns the entry path relative to its module (e.g. `"java/lang/Object.class"`).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the full `JImage` path (e.g. `"/java.base/java/lang/Object.class"`).
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// Returns the content offset relative to the start of the data section.
    #[must_use]
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Returns the uncompressed resource size in bytes.
    #[must_use]
    pub fn uncompressed_size(&self) -> usize {
        self.uncompressed_size
    }

    /// Returns the compressed size in bytes (`0` if stored uncompressed).
    #[must_use]
    pub fn compressed_size(&self) -> usize {
        self.compressed_size
    }
}

/// Options controlling `jimage list` formatting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListOptions {
    /// Print offset, uncompressed size, and compressed size columns alongside each entry.
    pub verbose: bool,
}

/// Summary returned by `JImage` extraction operations.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExtractReport {
    extracted_count: usize,
    extracted_bytes: u64,
}

impl ExtractReport {
    /// Returns the number of resource files extracted.
    #[must_use]
    pub fn extracted_count(&self) -> usize {
        self.extracted_count
    }

    /// Returns the total number of uncompressed bytes written.
    #[must_use]
    pub fn extracted_bytes(&self) -> u64 {
        self.extracted_bytes
    }
}

/// Formats `entries` in `OpenJDK` `jimage list` (or `jimage list --verbose`) format.
///
/// When `image_label` is `Some(label)`, writes the leading `jimage: <label>` header line.
///
/// # Errors
///
/// Returns an I/O error if writing to `writer` fails.
pub fn format_list<W: Write>(
    writer: &mut W,
    image_label: Option<&str>,
    entries: &[EntryInfo],
    options: &ListOptions,
) -> std::io::Result<()> {
    if let Some(label) = image_label {
        writeln!(writer, "jimage: {label}")?;
    }

    let mut current_module = "";
    for entry in entries {
        if entry.module != current_module {
            writeln!(writer)?;
            writeln!(writer, "Module: {}", entry.module)?;
            if options.verbose {
                writeln!(
                    writer,
                    "{} {} {} Entry",
                    pad_str("Offset", OFFSET_WIDTH, false),
                    pad_str("Size", SIZE_WIDTH, false),
                    pad_str("Compressed", COMPRESSED_WIDTH, false),
                )?;
            }
            current_module = &entry.module;
        }

        if options.verbose {
            writeln!(
                writer,
                "{} {} {} {}",
                pad_num(entry.offset, OFFSET_WIDTH),
                pad_num(entry.uncompressed_size, SIZE_WIDTH),
                pad_num(entry.compressed_size, COMPRESSED_WIDTH),
                entry.name
            )?;
        } else {
            writeln!(writer, "    {}", entry.name)?;
        }
    }

    Ok(())
}

/// Extracts `entries` from `image` into `target_dir`, enforcing path-traversal safety.
pub(crate) fn extract_entries(
    image: &Image,
    target_dir: &Path,
    entries: &[EntryInfo],
) -> Result<ExtractReport> {
    let mut extracted_count = 0usize;
    let mut extracted_bytes = 0u64;

    for entry in entries {
        if is_tree_info_resource(&entry.full_name) {
            continue;
        }
        let rel_path = sanitize_extract_path(&entry.full_name)?;
        let dest_path = target_dir.join(rel_path);
        if let Some(parent) = dest_path.parent() {
            ensure_directory(parent)?;
        }
        let resource = image.resource_at_slot(entry.slot_index)?;
        let bytes = resource.data();
        fs::write(&dest_path, bytes)?;
        extracted_count += 1;
        extracted_bytes = extracted_bytes.saturating_add(u64::try_from(bytes.len())?);
    }

    Ok(ExtractReport {
        extracted_count,
        extracted_bytes,
    })
}

fn ensure_directory(dir: &Path) -> Result<()> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(Error::CannotCreateDirectory(absolute_display(dir)));
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|_| Error::CannotCreateDirectory(absolute_display(dir)))?;
    Ok(())
}

fn absolute_display(path: &Path) -> String {
    if path.is_absolute() {
        return path.display().to_string();
    }
    std::env::current_dir().map_or_else(
        |_| path.display().to_string(),
        |cwd| cwd.join(path).display().to_string(),
    )
}

/// Validates and converts a canonical `JImage` resource path into a safe relative [`PathBuf`],
/// rejecting any path traversal attempts (`..`, absolute components, drive prefixes, backslashes,
/// or NUL bytes).
pub(crate) fn sanitize_extract_path(full_name: &str) -> Result<PathBuf> {
    if full_name.contains('\0') || full_name.contains('\\') {
        return Err(Error::PathTraversal(full_name.to_string()));
    }
    let trimmed = full_name.strip_prefix('/').unwrap_or(full_name);
    if trimmed.is_empty() {
        return Err(Error::PathTraversal(full_name.to_string()));
    }

    let mut clean = PathBuf::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains(':') {
            return Err(Error::PathTraversal(full_name.to_string()));
        }
        let seg_path = Path::new(segment);
        let mut components = seg_path.components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(os)), None) => clean.push(os),
            _ => return Err(Error::PathTraversal(full_name.to_string())),
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(Error::PathTraversal(full_name.to_string()));
    }
    Ok(clean)
}

/// A single `.class` verification failure discovered by [`Image::verify`].
#[cfg(feature = "cli")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifyFailure {
    entry: String,
    reason: String,
}

#[cfg(feature = "cli")]
impl VerifyFailure {
    /// Returns the full `JImage` path of the failing `.class` entry.
    #[must_use]
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// Returns the diagnostic reason why parsing or verification failed.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// Result summary of verifying `.class` entries inside a `JImage`.
#[cfg(feature = "cli")]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VerifyReport {
    verified_count: usize,
    failures: Vec<VerifyFailure>,
}

#[cfg(feature = "cli")]
impl VerifyReport {
    /// Returns the number of `.class` entries that verified successfully.
    #[must_use]
    pub fn verified_count(&self) -> usize {
        self.verified_count
    }

    /// Returns all `.class` entries that failed parsing or verification.
    #[must_use]
    pub fn failures(&self) -> &[VerifyFailure] {
        &self.failures
    }

    /// Returns `true` if every checked `.class` entry verified without errors.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Verifies every `.class` entry (excluding `module-info.class`, matching `OpenJDK` `jimage
/// verify`) in `entries` using `ristretto_classfile`.
#[cfg(feature = "cli")]
pub(crate) fn verify_entries(image: &Image, entries: &[EntryInfo]) -> VerifyReport {
    let mut verified_count = 0usize;
    let mut failures = Vec::new();

    for entry in entries {
        #[expect(
            clippy::case_sensitive_file_extension_comparisons,
            reason = "Java class files always use lowercase .class matching OpenJDK JImageTask.verify"
        )]
        if !entry.full_name.ends_with(".class") || entry.full_name.ends_with("module-info.class") {
            continue;
        }

        let result = image
            .resource_at_slot(entry.slot_index)
            .map_err(|err| err.to_string())
            .and_then(|resource| {
                let class_file = ristretto_classfile::ClassFile::from_slice(resource.data())
                    .map_err(|err| err.to_string())?;
                class_file.verify().map_err(|err| err.to_string())
            });

        match result {
            Ok(()) => verified_count += 1,
            Err(reason) => failures.push(VerifyFailure {
                entry: entry.full_name.clone(),
                reason,
            }),
        }
    }

    VerifyReport {
        verified_count,
        failures,
    }
}

fn split_module_and_name(full_name: &str) -> (String, String) {
    if let Some(after_leading) = full_name.strip_prefix('/')
        && let Some((module, rest)) = after_leading.split_once('/')
    {
        let trimmed = if rest.is_empty() {
            full_name.to_string()
        } else {
            rest.to_string()
        };
        return (module.to_string(), trimmed);
    }
    ("<unknown>".to_string(), full_name.to_string())
}

fn pad_str(value: &str, width: usize, right_align: bool) -> String {
    let len = value.len();
    if len == width {
        return value.to_string();
    }
    if len > width {
        return value.chars().take(width).collect();
    }
    let padding = width - len;
    let mut out = String::with_capacity(width);
    if right_align {
        for _ in 0..padding {
            out.push(' ');
        }
        out.push_str(value);
    } else {
        out.push_str(value);
        for _ in 0..padding {
            out.push(' ');
        }
    }
    out
}

fn pad_num(value: usize, width: usize) -> String {
    pad_str(&value.to_string(), width, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_tree_info_resource() {
        assert!(is_tree_info_resource("/modules"));
        assert!(is_tree_info_resource("/modules/java.base"));
        assert!(is_tree_info_resource("/packages"));
        assert!(is_tree_info_resource("/packages/java.lang"));
        assert!(!is_tree_info_resource("/java.base/java/lang/Object.class"));
    }

    #[test]
    fn test_sanitize_extract_path_blocks_traversal() {
        assert_eq!(
            sanitize_extract_path("/java.base/java/lang/Object.class").ok(),
            Some(PathBuf::from("java.base/java/lang/Object.class"))
        );
        for bad in [
            "",
            "/",
            "/../etc/passwd",
            "/java.base/../../evil.class",
            "/java.base/./evil.class",
            "/java.base/a\\b.class",
            "/java.base/C:/evil.class",
            "/java.base/nul\0.class",
            "/java.base//double.class",
        ] {
            assert!(
                matches!(sanitize_extract_path(bad), Err(Error::PathTraversal(_))),
                "expected PathTraversal for {bad:?}"
            );
        }
    }

    #[test]
    fn test_image_info_display_matches_openjdk() {
        let header = Header::new(30_204, 30_204, 622_961, 676_831);
        let info = ImageInfo::from_header(&header);
        assert_eq!(info.major_version(), 1);
        assert_eq!(info.minor_version(), 0);
        assert_eq!(info.flags(), 0);
        assert_eq!(info.resource_count(), 30_204);
        assert_eq!(info.table_length(), 30_204);
        assert_eq!(info.offsets_size(), 120_816);
        assert_eq!(info.redirects_size(), 120_816);
        assert_eq!(info.locations_size(), 622_961);
        assert_eq!(info.strings_size(), 676_831);
        assert_eq!(info.index_size(), 1_541_452);

        let expected = concat!(
            " Major Version:  1\n",
            " Minor Version:  0\n",
            " Flags:          0\n",
            " Resource Count: 30204\n",
            " Table Length:   30204\n",
            " Offsets Size:   120816\n",
            " Redirects Size: 120816\n",
            " Locations Size: 622961\n",
            " Strings Size:   676831\n",
            " Index Size:     1541452",
        );
        assert_eq!(info.to_string(), expected);
    }

    #[test]
    fn test_format_list_plain_and_verbose() -> std::io::Result<()> {
        let entries = vec![
            EntryInfo::new(
                "/java.base/java/lang/Object.class".to_string(),
                100,
                2412,
                0,
                0,
            ),
            EntryInfo::new(
                "/java.base/java/lang/String.class".to_string(),
                2512,
                50116,
                24333,
                1,
            ),
        ];

        let mut plain = Vec::new();
        format_list(
            &mut plain,
            Some("/jdk/lib/modules"),
            &entries,
            &ListOptions { verbose: false },
        )?;
        assert_eq!(
            String::from_utf8_lossy(&plain),
            "\
jimage: /jdk/lib/modules

Module: java.base
    java/lang/Object.class
    java/lang/String.class
"
        );

        let mut verbose = Vec::new();
        format_list(
            &mut verbose,
            Some("/jdk/lib/modules"),
            &entries,
            &ListOptions { verbose: true },
        )?;
        assert_eq!(
            String::from_utf8_lossy(&verbose),
            "\
jimage: /jdk/lib/modules

Module: java.base
Offset       Size       Compressed Entry
         100       2412          0 java/lang/Object.class
        2512      50116      24333 java/lang/String.class
"
        );
        Ok(())
    }

    struct FailAfterNLines(usize);

    impl Write for FailAfterNLines {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::other("simulated write failure"));
            }
            for &b in buf {
                if b == b'\n' {
                    self.0 = self.0.saturating_sub(1);
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_entry_info_getters_padding_split_and_directory_checks() -> Result<()> {
        let entry = EntryInfo::new(
            "/java.base/java/lang/Object.class".to_string(),
            100,
            2412,
            512,
            3,
        );
        assert_eq!(entry.module(), "java.base");
        assert_eq!(entry.name(), "java/lang/Object.class");
        assert_eq!(entry.full_name(), "/java.base/java/lang/Object.class");
        assert_eq!(entry.offset(), 100);
        assert_eq!(entry.uncompressed_size(), 2412);
        assert_eq!(entry.compressed_size(), 512);
        assert_eq!(entry.clone(), entry);
        assert_ne!(format!("{entry:?}"), "");

        // split_module_and_name edge cases
        assert_eq!(
            split_module_and_name("/mod/"),
            ("mod".to_string(), "/mod/".to_string())
        );
        assert_eq!(
            split_module_and_name("bare"),
            ("<unknown>".to_string(), "bare".to_string())
        );

        // pad_str truncation when len > width and exact fit when len == width
        assert_eq!(pad_str("abcdefgh", 4, false), "abcd");
        assert_eq!(pad_str("abcd", 4, false), "abcd");

        // format_list without image_label and with a failing writer
        let mut buf = Vec::new();
        format_list(
            &mut buf,
            None,
            std::slice::from_ref(&entry),
            &ListOptions::default(),
        )?;
        assert!(String::from_utf8_lossy(&buf).starts_with("\nModule: java.base\n"));

        for lines in [0, 1, 2, 3] {
            let _ = format_list(
                &mut FailAfterNLines(lines),
                Some("img"),
                std::slice::from_ref(&entry),
                &ListOptions { verbose: true },
            );
            let _ = format_list(
                &mut FailAfterNLines(lines),
                None,
                std::slice::from_ref(&entry),
                &ListOptions { verbose: false },
            );
        }

        // absolute_display with a relative path
        let rel = absolute_display(Path::new("relative/sub"));
        assert!(rel.ends_with("relative/sub") || rel.ends_with(r"relative\sub"));

        // ensure_directory fails when path exists as a regular file
        ristretto_test_util::init_wasi_tempdir();
        let tmp = tempfile::tempdir()?;
        let file_path = tmp.path().join("existing_file");
        fs::write(&file_path, b"x")?;
        assert!(matches!(
            ensure_directory(&file_path),
            Err(Error::CannotCreateDirectory(_))
        ));

        // extract_entries skips tree info resources
        let mut writer = crate::ImageWriter::new();
        writer.add_resource("/demo.mod/a.txt", b"hi".to_vec())?;
        let image = Image::from_bytes(writer.to_bytes()?)?;
        let tree_entry = EntryInfo::new("/modules/demo.mod".to_string(), 0, 0, 0, 0);
        let report = extract_entries(&image, tmp.path(), &[tree_entry])?;
        assert_eq!(report, ExtractReport::default());
        Ok(())
    }

    #[cfg(feature = "cli")]
    #[test]
    fn test_verify_entries_records_resource_read_error_and_reason() -> Result<()> {
        let mut writer = crate::ImageWriter::new().include_tree_resources(false);
        writer.add_resource("/demo.mod/Broken.class", vec![0u8; 32])?;
        let mut bytes = writer.to_bytes()?;
        // Truncate payload so resource_at_slot fails with an InvalidIndex error
        bytes.truncate(bytes.len() - 10);
        let image = Image::from_bytes(bytes)?;
        let report = image.verify(None)?;
        assert!(!report.is_ok());
        assert_eq!(report.failures().len(), 1);
        let failure = &report.failures()[0];
        assert_eq!(failure.entry(), "/demo.mod/Broken.class");
        assert_ne!(failure.reason(), "");
        assert_eq!(failure.clone(), *failure);
        assert_ne!(format!("{failure:?}"), "");
        assert_ne!(format!("{report:?}"), "");
        Ok(())
    }
}
