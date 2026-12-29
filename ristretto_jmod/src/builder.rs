//! Creating `JMOD` archives programmatically ([`JmodBuilder`]) or from filesystem/JAR inputs
//! ([`create_jmod`]).

use crate::error::{Error, Result};
use crate::exclude::ExcludePattern;
use crate::hash::compute_hashes_for_create;
use crate::module_info::{
    ModuleDescription, ModuleHashes, ModuleInfoPatch, ModuleResolution, WarnIfResolved,
    internal_to_dotted, patch_module_info, validate_module_version,
};
use crate::section::{JMOD_HEADER_LEN, JMOD_MAGIC, JmodSection, validate_relative_path};
use indexmap::IndexMap;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

/// Minimum timestamp accepted by `jmod --date` (`1980-01-01T00:00:02Z`), matching `OpenJDK`.
const DATE_MIN_SECONDS: i64 = 315_532_802;
/// Maximum timestamp accepted by `jmod --date` (`2099-12-31T23:59:59Z`), matching `OpenJDK`.
const DATE_MAX_SECONDS: i64 = 4_102_444_799;

/// Writer wrapper that shifts seek positions by `JMOD_HEADER_LEN` (`4`) so that [`ZipWriter`]
/// emits a self-contained 0-based `ZIP` stream directly after the 4-byte `JM\x01\x00` header.
pub(crate) struct OffsetWriter<W> {
    inner: W,
    offset: u64,
}

impl<W: Write + Seek> OffsetWriter<W> {
    pub(crate) fn new(mut inner: W, offset: u64) -> io::Result<Self> {
        inner.seek(SeekFrom::Start(offset))?;
        Ok(Self { inner, offset })
    }

    pub(crate) fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for OffsetWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for OffsetWriter<W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let raw_pos = match pos {
            SeekFrom::Start(n) => {
                let target = self.offset.checked_add(n).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "seek position overflow")
                })?;
                self.inner.seek(SeekFrom::Start(target))?
            }
            SeekFrom::End(delta) => self.inner.seek(SeekFrom::End(delta))?,
            SeekFrom::Current(delta) => self.inner.seek(SeekFrom::Current(delta))?,
        };
        if raw_pos < self.offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek before JMOD ZIP payload start",
            ));
        }
        Ok(raw_pos - self.offset)
    }
}

/// `ZIP` deflate compression level (`zip-0` through `zip-9`) for `jmod create --compress`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CompressionLevel(u8);

impl CompressionLevel {
    /// Default `OpenJDK` `jmod` compression level (`zip-6`).
    pub const DEFAULT: Self = Self(6);

    /// Construct a [`CompressionLevel`] from an integer in `0..=9`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if `level > 9`.
    pub fn new(level: u8) -> Result<Self> {
        if level > 9 {
            return Err(Error::InvalidOption(format!(
                "invalid compression level: zip-{level}"
            )));
        }
        Ok(Self(level))
    }

    /// Return the numeric compression level (`0..=9`).
    #[must_use]
    pub const fn level(self) -> u8 {
        self.0
    }
}

impl Default for CompressionLevel {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for CompressionLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "zip-{}", self.0)
    }
}

impl FromStr for CompressionLevel {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let Some(digit) = s.strip_prefix("zip-") else {
            return Err(Error::InvalidOption(format!(
                "invalid value for --compress: {s}"
            )));
        };
        if digit.len() != 1 {
            return Err(Error::InvalidOption(format!(
                "invalid value for --compress: {s}"
            )));
        }
        let level = digit
            .parse::<u8>()
            .map_err(|_| Error::InvalidOption(format!("invalid value for --compress: {s}")))?;
        Self::new(level)
    }
}

/// Validated UTC timestamp for reproducible `JMOD` entry modification times (`--date`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EntryTimestamp {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl EntryTimestamp {
    /// Parse an `ISO-8601` extended offset date-time string with optional time zone
    /// (for example, `"2022-02-12T12:30:00-05:00"`, `"2022-02-12T12:30:00Z"`, or
    /// `"2022-02-12T12:30:00+02:00[Europe/Paris]"`), convert to UTC, and validate that it lies
    /// within the `OpenJDK` `ZIP` range `1980-01-01T00:00:02Z..=2099-12-31T23:59:59Z`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if the input is not a valid `ISO-8601` offset date-time or
    /// falls outside the permitted range.
    pub fn parse_iso8601(input: &str) -> Result<Self> {
        let ts = if let Ok(ts) = input.parse::<Timestamp>() {
            ts
        } else if let Ok(zoned) = input.parse::<jiff::ZonedDateTime>() {
            zoned.timestamp()
        } else {
            return Err(Error::InvalidOption(format!(
                "invalid value for --date: {input}"
            )));
        };

        let secs = ts.as_second();
        if !(DATE_MIN_SECONDS..=DATE_MAX_SECONDS).contains(&secs) {
            return Err(Error::InvalidOption(format!(
                "date {input} is out of valid range 1980-01-01T00:00:02Z to 2099-12-31T23:59:59Z"
            )));
        }

        let dt = TimeZone::UTC.to_datetime(ts);
        let year = u16::try_from(dt.year())
            .map_err(|_| Error::InvalidOption(format!("date {input} year out of range")))?;
        let month = u8::try_from(dt.month())
            .map_err(|_| Error::InvalidOption(format!("date {input} month out of range")))?;
        let day = u8::try_from(dt.day())
            .map_err(|_| Error::InvalidOption(format!("date {input} day out of range")))?;
        let hour = u8::try_from(dt.hour())
            .map_err(|_| Error::InvalidOption(format!("date {input} hour out of range")))?;
        let minute = u8::try_from(dt.minute())
            .map_err(|_| Error::InvalidOption(format!("date {input} minute out of range")))?;
        let second = u8::try_from(dt.second())
            .map_err(|_| Error::InvalidOption(format!("date {input} second out of range")))?;

        Ok(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }

    /// Return the UTC `(year, month, day, hour, minute, second)` components.
    #[must_use]
    pub const fn utc_parts(self) -> (u16, u8, u8, u8, u8, u8) {
        (
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        )
    }

    pub(crate) fn to_zip_datetime(self) -> Result<ZipDateTime> {
        ZipDateTime::from_date_and_time(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        )
        .map_err(|err| Error::InvalidOption(format!("invalid ZIP timestamp: {err}")))
    }
}

impl FromStr for EntryTimestamp {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse_iso8601(s)
    }
}

/// Options for creating a `JMOD` archive via [`create_jmod`].
#[derive(Clone, Debug, Default)]
pub struct CreateOptions {
    /// Directories and/or `.jar` files supplying `classes/` entries.
    pub class_path: Vec<PathBuf>,
    /// Directories supplying native command executables (`bin/`).
    pub cmds: Vec<PathBuf>,
    /// Directories supplying user-editable configuration files (`conf/`).
    pub config: Vec<PathBuf>,
    /// Directories supplying C/C++ header files (`include/`).
    pub header_files: Vec<PathBuf>,
    /// Directories supplying legal notice files (`legal/`).
    pub legal_notices: Vec<PathBuf>,
    /// Directories supplying native shared libraries (`lib/`).
    pub libs: Vec<PathBuf>,
    /// Directories supplying man pages (`man/`).
    pub man_pages: Vec<PathBuf>,
    /// Optional main class to record in `ModuleMainClass`.
    pub main_class: Option<String>,
    /// Optional module version to record in `Module`.
    pub module_version: Option<String>,
    /// Optional target platform to record in `ModuleTarget` (for example, `"linux-amd64"`).
    pub target_platform: Option<String>,
    /// Set `DO_NOT_RESOLVE_BY_DEFAULT` in `ModuleResolution`.
    pub do_not_resolve_by_default: bool,
    /// Optional resolution warning reason in `ModuleResolution`.
    pub warn_if_resolved: Option<WarnIfResolved>,
    /// Compiled `--exclude` patterns applied to relative paths.
    pub excludes: Vec<ExcludePattern>,
    /// Deflate compression level (`zip-0`..=`zip-9`, default `zip-6`).
    pub compress: CompressionLevel,
    /// Optional fixed UTC timestamp for reproducible archives (`--date`).
    pub date: Option<EntryTimestamp>,
    /// Module path entries used when `--hash-modules` is specified.
    pub module_path: Vec<PathBuf>,
    /// Optional regular expression selecting dependent modules to hash into `ModuleHashes`.
    pub hash_modules: Option<String>,
    /// Allow overwriting an existing output file (defaults to `false`, matching `OpenJDK`).
    pub overwrite: bool,
}

/// Report returned by [`create_jmod`], including non-fatal warnings (such as ignored duplicate
/// entries).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CreateReport {
    /// Non-fatal warning messages collected while building the archive.
    pub warnings: Vec<String>,
    /// Number of entries written to the `JMOD` archive.
    pub entry_count: usize,
}

#[derive(Clone, Debug)]
struct PendingEntry {
    bytes: Vec<u8>,
    unix_mode: Option<u32>,
}

/// Programmatic builder for assembling `JMOD` archives in memory or directly to disk.
#[derive(Clone, Debug, Default)]
pub struct JmodBuilder {
    module_info: Option<Vec<u8>>,
    sections: BTreeMap<JmodSection, BTreeMap<String, PendingEntry>>,
    main_class: Option<String>,
    module_version: Option<String>,
    target_platform: Option<String>,
    do_not_resolve_by_default: bool,
    warn_if_resolved: Option<WarnIfResolved>,
    hashes: Option<ModuleHashes>,
    compress: CompressionLevel,
    date: Option<EntryTimestamp>,
}

impl JmodBuilder {
    /// Create a new empty [`JmodBuilder`] using default `zip-6` compression.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the `ZIP` compression level (`zip-0`..=`zip-9`).
    #[must_use]
    pub const fn compression(mut self, level: CompressionLevel) -> Self {
        self.compress = level;
        self
    }

    /// Set a fixed UTC timestamp for every entry in the archive.
    #[must_use]
    pub const fn date(mut self, timestamp: EntryTimestamp) -> Self {
        self.date = Some(timestamp);
        self
    }

    /// Set `ModuleMainClass` (dotted or internal JVM class name).
    #[must_use]
    pub fn main_class(mut self, main_class: impl Into<String>) -> Self {
        self.main_class = Some(main_class.into());
        self
    }

    /// Set the module version recorded in the `Module` attribute.
    #[must_use]
    pub fn module_version(mut self, version: impl Into<String>) -> Self {
        self.module_version = Some(version.into());
        self
    }

    /// Set the target platform recorded in `ModuleTarget`.
    #[must_use]
    pub fn target_platform(mut self, platform: impl Into<String>) -> Self {
        self.target_platform = Some(platform.into());
        self
    }

    /// Set whether `DO_NOT_RESOLVE_BY_DEFAULT` is recorded in `ModuleResolution`.
    #[must_use]
    pub const fn do_not_resolve_by_default(mut self, enabled: bool) -> Self {
        self.do_not_resolve_by_default = enabled;
        self
    }

    /// Set the `--warn-if-resolved` reason recorded in `ModuleResolution`.
    #[must_use]
    pub const fn warn_if_resolved(mut self, reason: WarnIfResolved) -> Self {
        self.warn_if_resolved = Some(reason);
        self
    }

    /// Set the `ModuleHashes` attribute to embed in `classes/module-info.class`.
    #[must_use]
    pub fn hashes(mut self, hashes: ModuleHashes) -> Self {
        self.hashes = Some(hashes);
        self
    }

    /// Set the raw `classes/module-info.class` bytes.
    pub fn set_module_info(&mut self, bytes: Vec<u8>) -> &mut Self {
        self.module_info = Some(bytes);
        self
    }

    /// Add an entry to `section` with a section-relative path (for example,
    /// `(JmodSection::Classes, "pkg/Main.class", bytes)`).
    ///
    /// Adding `"module-info.class"` under [`JmodSection::Classes`] sets the module descriptor.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidEntryPath`] if `relative_path` is empty, absolute, or attempts path
    /// traversal.
    pub fn add_entry(
        &mut self,
        section: JmodSection,
        relative_path: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<&mut Self> {
        self.add_entry_with_mode(section, relative_path, bytes, None)
    }

    /// Add an entry with an optional POSIX permission mode (for example, `0o755` for `bin/`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidEntryPath`] if `relative_path` is invalid or unsafe.
    pub fn add_entry_with_mode(
        &mut self,
        section: JmodSection,
        relative_path: impl Into<String>,
        bytes: Vec<u8>,
        unix_mode: Option<u32>,
    ) -> Result<&mut Self> {
        let rel = relative_path.into();
        validate_relative_path(&rel, false)?;
        check_named_package(section, &rel)?;
        if section == JmodSection::Classes && rel == "module-info.class" {
            self.module_info = Some(bytes);
            return Ok(self);
        }
        self.sections
            .entry(section)
            .or_default()
            .entry(rel)
            .or_insert(PendingEntry { bytes, unix_mode });
        Ok(self)
    }

    /// Check whether an entry already exists in `section`.
    #[must_use]
    pub fn contains_entry(&self, section: JmodSection, relative_path: &str) -> bool {
        if section == JmodSection::Classes && relative_path == "module-info.class" {
            return self.module_info.is_some();
        }
        self.sections
            .get(&section)
            .is_some_and(|entries| entries.contains_key(relative_path))
    }

    /// Build and serialize the complete `JMOD` archive into `writer`, returning the number of
    /// entries written.
    ///
    /// Automatically discovers module packages from `classes/` entries and patches
    /// `classes/module-info.class` with `ModulePackages`, `ModuleVersion`, `ModuleMainClass`,
    /// `ModuleTarget`, `ModuleResolution`, and `ModuleHashes` before writing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingModuleInfo`] if `classes/module-info.class` was not supplied, or
    /// [`Error::ClassFile`], [`Error::InvalidOption`], [`Error::Zip`], or [`Error::Io`] on build
    /// failure.
    pub fn write_to<W: Write + Seek>(&self, mut writer: W) -> Result<usize> {
        let Some(raw_module_info) = self.module_info.as_deref() else {
            return Err(Error::MissingModuleInfo);
        };

        if let Some(version) = &self.module_version {
            validate_module_version(version)?;
        }

        let base_desc = ModuleDescription::from_bytes(raw_module_info)?;
        let packages = self.collect_packages(&base_desc);

        let resolution =
            ModuleResolution::new(self.do_not_resolve_by_default, self.warn_if_resolved);
        let patch = ModuleInfoPatch {
            module_version: self.module_version.clone(),
            main_class: self.main_class.clone(),
            packages: if packages.is_empty() {
                None
            } else {
                Some(packages)
            },
            target_platform: self.target_platform.clone(),
            resolution: (!resolution.is_empty()).then_some(resolution),
            hashes: self.hashes.clone(),
        };
        let patched_module_info = patch_module_info(raw_module_info, &patch)?;

        // Write 4-byte JMOD magic header at offset 0.
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&JMOD_MAGIC)?;

        let offset_writer = OffsetWriter::new(writer, JMOD_HEADER_LEN as u64)?;
        let mut zip = ZipWriter::new(offset_writer);

        let mut base_opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(i64::from(self.compress.level())));
        if let Some(ts) = self.date {
            base_opts = base_opts.last_modified_time(ts.to_zip_datetime()?);
        }

        let mut count = 0usize;

        // OpenJDK writes `classes/module-info.class` first.
        zip.start_file("classes/module-info.class", base_opts)?;
        zip.write_all(&patched_module_info)?;
        count += 1;

        // Then write every section in canonical OpenJDK order, with entries sorted per section.
        for section in JmodSection::ALL {
            let Some(entries) = self.sections.get(&section) else {
                continue;
            };
            for (rel_path, entry) in entries {
                let full_name = section.entry_path(rel_path);
                let opts = match entry.unix_mode {
                    Some(mode) => base_opts.unix_permissions(mode),
                    None => base_opts,
                };
                zip.start_file(full_name, opts)?;
                zip.write_all(&entry.bytes)?;
                count += 1;
            }
        }

        let mut finished = zip.finish()?.into_inner();
        finished.flush()?;
        Ok(count)
    }

    /// Build the complete `JMOD` archive and return it as an in-memory byte vector.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::write_to`].
    pub fn build_bytes(&self) -> Result<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        let _ = self.write_to(&mut cursor)?;
        Ok(cursor.into_inner())
    }

    /// Build and write the `JMOD` archive to `path`, returning the number of entries written.
    ///
    /// # Errors
    ///
    /// Returns [`Error::FileAlreadyExists`] if `path` already exists and `overwrite` is `false`,
    /// or any error from [`Self::write_to`].
    pub fn write_file(&self, path: impl AsRef<Path>, overwrite: bool) -> Result<usize> {
        let output = path.as_ref();
        if !overwrite && output.exists() {
            return Err(Error::FileAlreadyExists(output.to_path_buf()));
        }
        if let Some(parent) = output.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(output)?;
        match self.write_to(file) {
            Ok(count) => Ok(count),
            Err(err) => {
                // Avoid leaving a partial/corrupt jmod file on failure.
                let _ = fs::remove_file(output);
                Err(err)
            }
        }
    }

    fn collect_packages(&self, base_desc: &ModuleDescription) -> Vec<String> {
        let mut packages: BTreeSet<String> = base_desc.packages.iter().cloned().collect();
        for exp in &base_desc.exports {
            packages.insert(exp.package.clone());
        }
        for open in &base_desc.opens {
            packages.insert(open.package.clone());
        }
        if let Some(class_entries) = self.sections.get(&JmodSection::Classes) {
            for rel_path in class_entries.keys() {
                if let Some(pkg) = package_from_class_entry(rel_path) {
                    packages.insert(pkg);
                }
            }
        }
        packages.into_iter().collect()
    }
}

/// Create a `JMOD` archive at `output` using filesystem directories and JAR files specified in
/// [`CreateOptions`].
///
/// # Errors
///
/// Returns [`Error::FileAlreadyExists`] if `output` exists and `!options.overwrite`,
/// [`Error::MissingModuleInfo`] if no `module-info.class` is found on `class_path`,
/// [`Error::InvalidOption`] on invalid option combinations (such as `--hash-modules` without
/// `--module-path`), or [`Error::Io`] / [`Error::Zip`] / [`Error::ClassFile`] on failure.
pub fn create_jmod(output: impl AsRef<Path>, options: &CreateOptions) -> Result<CreateReport> {
    let output_path = output.as_ref();
    if !options.overwrite && output_path.exists() {
        return Err(Error::FileAlreadyExists(output_path.to_path_buf()));
    }
    if options.hash_modules.is_some() && options.module_path.is_empty() {
        return Err(Error::InvalidOption(
            "--module-path must be specified when hashing modules".to_string(),
        ));
    }
    if let Some(version) = &options.module_version {
        validate_module_version(version)?;
    }

    let mut builder = JmodBuilder::new()
        .compression(options.compress)
        .do_not_resolve_by_default(options.do_not_resolve_by_default);
    if let Some(ts) = options.date {
        builder = builder.date(ts);
    }
    if let Some(main_class) = &options.main_class {
        builder = builder.main_class(main_class.clone());
    }
    if let Some(version) = &options.module_version {
        builder = builder.module_version(version.clone());
    }
    if let Some(platform) = &options.target_platform {
        builder = builder.target_platform(platform.clone());
    }
    if let Some(reason) = options.warn_if_resolved {
        builder = builder.warn_if_resolved(reason);
    }

    let mut warnings = Vec::new();

    // 1. Process --class-path (directories and .jar files)
    add_class_path_entries(
        &mut builder,
        &options.class_path,
        &options.excludes,
        &mut warnings,
    )?;

    // 2. Process all non-classes sections in canonical OpenJDK order
    let section_inputs: [(JmodSection, &[PathBuf]); 6] = [
        (JmodSection::Conf, &options.config),
        (JmodSection::Include, &options.header_files),
        (JmodSection::Legal, &options.legal_notices),
        (JmodSection::Man, &options.man_pages),
        (JmodSection::Bin, &options.cmds),
        (JmodSection::Lib, &options.libs),
    ];
    for (section, dirs) in section_inputs {
        add_section_directories(
            &mut builder,
            section,
            dirs,
            &options.excludes,
            &mut warnings,
        )?;
    }

    let Some(raw_module_info) = builder.module_info.as_deref() else {
        return Err(Error::MissingModuleInfo);
    };

    // 3. Optionally compute ModuleHashes if --hash-modules was supplied
    if let Some(pattern) = &options.hash_modules {
        let desc = ModuleDescription::from_bytes(raw_module_info)?;
        match compute_hashes_for_create(&desc, &options.module_path, pattern)? {
            Some(hashes) => {
                builder = builder.hashes(hashes);
            }
            None => {
                warnings.push(format!(
                    "No hashes recorded: no module matching \"{pattern}\" found to record hashes"
                ));
            }
        }
    }

    let entry_count = builder.write_file(output_path, options.overwrite)?;
    Ok(CreateReport {
        warnings,
        entry_count,
    })
}

fn add_class_path_entries(
    builder: &mut JmodBuilder,
    class_path: &[PathBuf],
    excludes: &[ExcludePattern],
    warnings: &mut Vec<String>,
) -> Result<()> {
    for cp_entry in class_path {
        if !cp_entry.exists() {
            return Err(Error::InvalidOption(format!(
                "path not found: {}",
                cp_entry.display()
            )));
        }
        if cp_entry.is_dir() {
            add_directory_section(builder, JmodSection::Classes, cp_entry, excludes, warnings)?;
        } else if cp_entry
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        {
            add_jar_classes(builder, cp_entry, warnings)?;
        } else {
            return Err(Error::InvalidOption(format!(
                "invalid class-path entry (must be a directory or .jar file): {}",
                cp_entry.display()
            )));
        }
    }
    Ok(())
}

fn add_section_directories(
    builder: &mut JmodBuilder,
    section: JmodSection,
    dirs: &[PathBuf],
    excludes: &[ExcludePattern],
    warnings: &mut Vec<String>,
) -> Result<()> {
    for dir in dirs {
        if !dir.exists() {
            return Err(Error::InvalidOption(format!(
                "path not found: {}",
                dir.display()
            )));
        }
        if !dir.is_dir() {
            return Err(Error::InvalidOption(format!(
                "not a directory: {}",
                dir.display()
            )));
        }
        add_directory_section(builder, section, dir, excludes, warnings)?;
    }
    Ok(())
}

fn add_directory_section(
    builder: &mut JmodBuilder,
    section: JmodSection,
    root: &Path,
    excludes: &[ExcludePattern],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut collected: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in WalkDir::new(root).follow_links(true) {
        let entry = entry.map_err(|err| {
            let io_err = err
                .into_io_error()
                .unwrap_or_else(|| io::Error::other("directory walk failed"));
            Error::Io(io_err)
        })?;
        if entry.file_type().is_dir() {
            continue;
        }
        let rel_path = entry
            .path()
            .strip_prefix(root)
            .map_err(|_| Error::InvalidEntryPath(entry.path().display().to_string()))?;
        let rel_str = path_to_slash_string(rel_path)?;

        if rel_str == "module-info.class" {
            if section == JmodSection::Classes {
                if builder.module_info.is_none() {
                    let bytes = fs::read(entry.path())?;
                    builder.set_module_info(bytes);
                } else {
                    warnings.push(format!(
                        "ignoring duplicate entry module-info.class in section {section}"
                    ));
                }
            } else {
                warnings.push(format!(
                    "ignoring entry module-info.class in section {section}"
                ));
            }
            continue;
        }

        if excludes.iter().any(|pat| pat.matches(&rel_str)) {
            // The JDK discovers packages from every class-path entry before filtering resources.
            check_named_package(section, &rel_str)?;
            continue;
        }

        if builder.contains_entry(section, &rel_str) {
            warnings.push(format!(
                "ignoring duplicate entry {rel_str} in section {section}"
            ));
            continue;
        }

        collected.insert(rel_str, entry.path().to_path_buf());
    }

    for (rel_str, full_path) in collected {
        let bytes = fs::read(&full_path)?;
        let unix_mode = read_unix_mode(&full_path);
        builder.add_entry_with_mode(section, rel_str, bytes, unix_mode)?;
    }
    Ok(())
}

fn add_jar_classes(
    builder: &mut JmodBuilder,
    jar_path: &Path,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let file = File::open(jar_path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut jar_entries: IndexMap<String, Vec<u8>> = IndexMap::new();

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.into_owned();
        let cap = usize::try_from(entry.size()).unwrap_or(0).min(64 * 1024);
        let mut data = Vec::with_capacity(cap);
        entry.read_to_end(&mut data)?;

        if name == "module-info.class" {
            if builder.module_info.is_none() {
                builder.set_module_info(data);
            } else {
                warnings.push(
                    "ignoring duplicate entry module-info.class in section classes".to_string(),
                );
            }
            continue;
        }
        if name.ends_with("/module-info.class") {
            continue;
        }
        if builder.contains_entry(JmodSection::Classes, &name) || jar_entries.contains_key(&name) {
            warnings.push(format!(
                "ignoring duplicate entry {name} in section classes"
            ));
            continue;
        }
        jar_entries.insert(name, data);
    }

    for (name, data) in jar_entries {
        builder.add_entry(JmodSection::Classes, name, data)?;
    }
    Ok(())
}

fn path_to_slash_string(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        let std::path::Component::Normal(seg) = component else {
            return Err(Error::InvalidEntryPath(path.display().to_string()));
        };
        let text = seg
            .to_str()
            .ok_or_else(|| Error::InvalidEntryPath(path.display().to_string()))?;
        parts.push(text);
    }
    Ok(parts.join("/"))
}

#[cfg(unix)]
fn read_unix_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn read_unix_mode(_path: &Path) -> Option<u32> {
    None
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "OpenJDK treats only the lowercase .class suffix as bytecode"
)]
fn check_named_package(section: JmodSection, path: &str) -> Result<()> {
    if section == JmodSection::Classes
        && path.ends_with(".class")
        && !path.contains('/')
        && path != "module-info.class"
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{path} in the unnamed package"),
        )
        .into());
    }
    Ok(())
}

/// Extract a dotted Java package name from a relative `classes/` entry path if it resides in a
/// valid non-`META-INF` Java package directory.
fn package_from_class_entry(rel_path: &str) -> Option<String> {
    let (dir, _file) = rel_path.rsplit_once('/')?;
    if dir.is_empty() || dir == "META-INF" || dir.starts_with("META-INF/") {
        return None;
    }
    if !dir.split('/').all(is_valid_java_identifier) {
        return None;
    }
    Some(internal_to_dotted(dir))
}

fn is_valid_java_identifier(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    if !chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$') {
        return false;
    }
    !matches!(
        segment,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "false"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "true"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "_"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_writer_flush_and_seek_errors() {
        let buf = Cursor::new(vec![0u8; 16]);
        let mut writer = OffsetWriter::new(buf, 4).unwrap();
        writer.write_all(b"abcd").unwrap();
        writer.flush().unwrap();

        // Seek overflow
        let err = writer.seek(SeekFrom::Start(u64::MAX)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Seek before payload start via Current and End
        let err = writer.seek(SeekFrom::Current(-10)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = writer.seek(SeekFrom::End(-15)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Valid relative seek
        assert_eq!(writer.seek(SeekFrom::Start(2)).unwrap(), 2);
        assert_eq!(writer.seek(SeekFrom::Current(1)).unwrap(), 3);
        let inner = writer.into_inner().into_inner();
        assert_eq!(inner.get(4..8), Some(b"abcd".as_slice()));
    }

    #[test]
    fn entry_timestamp_zoned_and_invalid_zip_datetime() {
        // Explicit ZonedDateTime format with IANA zone
        let zoned =
            EntryTimestamp::parse_iso8601("2022-02-12T12:30:00+02:00[Europe/Paris]").unwrap();
        assert_eq!(zoned.utc_parts(), (2022, 2, 12, 10, 30, 0));

        // Synthetic out-of-range EntryTimestamp fails to_zip_datetime
        let bad = EntryTimestamp {
            year: 1979,
            month: 0,
            day: 0,
            hour: 99,
            minute: 99,
            second: 99,
        };
        assert!(bad.to_zip_datetime().is_err());
    }

    #[test]
    fn path_to_slash_string_rejects_non_normal_and_non_utf8() {
        assert!(matches!(
            path_to_slash_string(Path::new("/abs/path")),
            Err(Error::InvalidEntryPath(_))
        ));
        assert!(matches!(
            path_to_slash_string(Path::new("../escape")),
            Err(Error::InvalidEntryPath(_))
        ));
        assert_eq!(
            path_to_slash_string(Path::new("a/b/c.class")).unwrap(),
            "a/b/c.class"
        );

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let invalid = Path::new(OsStr::from_bytes(b"dir/\xff.class"));
            assert!(matches!(
                path_to_slash_string(invalid),
                Err(Error::InvalidEntryPath(_))
            ));
        }
    }

    #[test]
    fn package_from_class_entry_and_java_identifier_edge_cases() {
        assert_eq!(package_from_class_entry("Root.class"), None);
        assert_eq!(package_from_class_entry("/Leading.class"), None);
        assert_eq!(package_from_class_entry("META-INF/MANIFEST.MF"), None);
        assert_eq!(
            package_from_class_entry("META-INF/versions/17/A.class"),
            None
        );
        assert_eq!(package_from_class_entry("a//b/A.class"), None);
        assert_eq!(package_from_class_entry("1bad/A.class"), None);
        assert_eq!(package_from_class_entry("a-b/A.class"), None);
        assert_eq!(package_from_class_entry("class/A.class"), None);
        assert_eq!(package_from_class_entry("_/A.class"), None);
        assert_eq!(
            package_from_class_entry("com/$pkg_1/Foo.class").as_deref(),
            Some("com.$pkg_1")
        );

        assert!(!is_valid_java_identifier(""));
        assert!(!is_valid_java_identifier("1abc"));
        assert!(!is_valid_java_identifier("a-b"));
        assert!(!is_valid_java_identifier("class"));
        assert!(!is_valid_java_identifier("_"));
        assert!(is_valid_java_identifier("$valid_1"));
    }
}
