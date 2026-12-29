//! Core JAR archive creation, listing, extraction, and updating APIs (in-memory and file-based).

use crate::error::{Error, Result};
use crate::manifest::{MAIN_CLASS, MANIFEST_ENTRY_NAME, META_INF_DIR, MULTI_RELEASE, Manifest};
use crate::module::{
    MODULE_INFO_ENTRY_NAME, ModuleInfoUpdates, ModuleResolutionFlags, compute_module_hashes,
    module_name_from_bytes, package_from_entry_name, update_module_info_bytes,
};
use crate::timestamp::{JarTimestamp, format_zip_datetime_verbose};
use indexmap::IndexMap;
use ristretto_classfile::JAVA_9;
use std::collections::{BTreeSet, HashSet};
use std::fmt::{self, Display};
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Compression mode for JAR entries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Compression {
    /// Standard ZIP Deflate compression (default).
    #[default]
    Deflated,
    /// Stored uncompressed (`-0` / `--no-compress`).
    Stored,
}

impl Compression {
    const fn to_zip(self) -> CompressionMethod {
        match self {
            Self::Deflated => CompressionMethod::Deflated,
            Self::Stored => CompressionMethod::Stored,
        }
    }

    const fn from_zip(method: CompressionMethod) -> Self {
        match method {
            CompressionMethod::Stored => Self::Stored,
            _ => Self::Deflated,
        }
    }
}

/// Metadata for a single entry inside a JAR archive (returned by [`list_jar`] / [`list_jar_bytes`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JarEntry {
    /// Archive entry path (forward-slash separated; directories end with `/`).
    pub name: String,
    /// Uncompressed size in bytes.
    pub size: u64,
    /// Compressed size in bytes.
    pub compressed_size: u64,
    /// Whether this entry is a directory.
    pub is_dir: bool,
    /// Compression method used for this entry.
    pub compression: Compression,
    /// Last-modified DOS timestamp stored in the ZIP header.
    pub last_modified: Option<zip::DateTime>,
    /// CRC-32 checksum.
    pub crc32: u32,
}

impl JarEntry {
    /// Format this entry in `OpenJDK` `jar -tvf` verbose listing format.
    #[must_use]
    pub fn format_verbose(&self) -> String {
        let dt = self.last_modified.unwrap_or_default();
        let formatted_date = format_zip_datetime_verbose(dt);
        format!("{:>6} {} {}", self.size, formatted_date, self.name)
    }
}

/// Verbose progress event emitted during JAR creation, update, or extraction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArchiveEvent {
    /// Added `META-INF/MANIFEST.MF`.
    AddedManifest,
    /// Updated `META-INF/MANIFEST.MF`.
    UpdatedManifest,
    /// Added a `module-info.class` descriptor.
    AddedModuleInfo(String),
    /// Updated a `module-info.class` descriptor.
    UpdatedModuleInfo(String),
    /// Added an archive entry during create or update.
    Adding {
        /// Archive entry name.
        name: String,
        /// Uncompressed byte length.
        uncompressed: u64,
        /// Compressed byte length.
        compressed: u64,
        /// Whether the entry was stored uncompressed.
        stored: bool,
    },
    /// Created a directory during extraction.
    CreatedDir(String),
    /// Inflated a compressed file during extraction.
    Inflated(String),
    /// Extracted an uncompressed (stored) file during extraction.
    Extracted(String),
    /// Skipped an already-existing file during extraction with `-k`/`--keep-old-files`.
    SkippedExisting(String),
}

impl Display for ArchiveEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AddedManifest => write!(f, "added manifest"),
            Self::UpdatedManifest => write!(f, "updated manifest"),
            Self::AddedModuleInfo(name) => write!(f, "added module-info: {name}"),
            Self::UpdatedModuleInfo(name) => write!(f, "updated module-info: {name}"),
            Self::Adding {
                name,
                uncompressed,
                compressed,
                stored,
            } => {
                if *stored {
                    write!(
                        f,
                        "adding: {name}(in = {uncompressed}) (out= {compressed})(stored 0%)"
                    )
                } else {
                    let pct = if *uncompressed == 0 {
                        0i64
                    } else {
                        let unc = i128::from(*uncompressed);
                        let cmp = i128::from(*compressed);
                        i64::try_from(((unc - cmp) * 100) / unc).unwrap_or(0)
                    };
                    write!(
                        f,
                        "adding: {name}(in = {uncompressed}) (out= {compressed})(deflated {pct}%)"
                    )
                }
            }
            Self::CreatedDir(name) => write!(f, "  created: {name}"),
            Self::Inflated(name) => write!(f, " inflated: {name}"),
            Self::Extracted(name) => write!(f, "extracted: {name}"),
            Self::SkippedExisting(name) => write!(f, "  skipped: {name} exists"),
        }
    }
}

/// Configuration for `--hash-modules` computation during JAR creation or update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HashModulesConfig {
    /// Regular expression matching dependent module names to hash.
    pub pattern: String,
    /// Module path directories and/or modular JAR/JMOD files to search.
    pub module_path: Vec<PathBuf>,
}

/// An in-memory or staged archive item queued inside [`JarBuilder`] or [`UpdateOptions`].
#[derive(Clone, Debug)]
struct StagedEntry {
    name: String,
    is_dir: bool,
    data: Vec<u8>,
    last_modified: Option<JarTimestamp>,
    release: Option<u16>,
    compression: Option<Compression>,
}

/// Builder for creating JAR archives in memory or on disk.
///
/// Works on both native targets and `wasm32-wasip3`.
///
/// # Examples
///
/// ```rust
/// use ristretto_jar::{JarBuilder, list_jar_bytes};
///
/// let bytes = JarBuilder::new()
///     .main_class("com.example.Main")
///     .add_bytes("com/example/Main.class", b"placeholder")
///     .finish_bytes()?;
///
/// let entries = list_jar_bytes(&bytes)?;
/// assert!(entries.iter().any(|e| e.name == "META-INF/MANIFEST.MF"));
/// assert!(entries.iter().any(|e| e.name == "com/example/Main.class"));
/// # Ok::<(), ristretto_jar::Error>(())
/// ```
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "builder directly represents independent JAR CLI boolean modifiers"
)]
pub struct JarBuilder {
    manifest: Option<Manifest>,
    no_manifest: bool,
    main_class: Option<String>,
    strict_main_class_conflict: bool,
    compression: Compression,
    timestamp: Option<JarTimestamp>,
    module_version: Option<String>,
    module_resolution: ModuleResolutionFlags,
    hash_modules: Option<HashModulesConfig>,
    preserve_paths: bool,
    entries: Vec<StagedEntry>,
    has_release_entries: bool,
}

impl JarBuilder {
    /// Create a new JAR builder with default settings (Deflate compression, default manifest).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Merge a custom manifest into the generated JAR manifest (`-m` / `--manifest`).
    #[must_use]
    pub fn manifest(mut self, manifest: Manifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    /// Suppress generation of `META-INF/MANIFEST.MF` (`-M` / `--no-manifest`).
    #[must_use]
    pub fn no_manifest(mut self, no_manifest: bool) -> Self {
        self.no_manifest = no_manifest;
        self
    }

    /// Set the application entry point (`-e` / `--main-class`), written to `Main-Class` in the
    /// manifest and `ModuleMainClass` in `module-info.class` (if present).
    #[must_use]
    pub fn main_class(mut self, main_class: impl Into<String>) -> Self {
        self.main_class = Some(main_class.into());
        self
    }

    /// Enforce `OpenJDK` CLI conflict check rejecting `-e` together with a user manifest that
    /// already specifies `Main-Class`.
    #[must_use]
    pub fn strict_main_class_conflict(mut self, strict: bool) -> Self {
        self.strict_main_class_conflict = strict;
        self
    }

    /// Set compression mode (`Deflated` or `Stored`).
    #[must_use]
    pub fn compression(mut self, compression: Compression) -> Self {
        self.compression = compression;
        self
    }

    /// Set a reproducible timestamp applied to every entry (`--date`).
    #[must_use]
    pub fn timestamp(mut self, timestamp: JarTimestamp) -> Self {
        self.timestamp = Some(timestamp);
        self
    }

    /// Set an optional reproducible timestamp.
    #[must_use]
    pub fn maybe_timestamp(mut self, timestamp: Option<JarTimestamp>) -> Self {
        self.timestamp = timestamp;
        self
    }

    /// Set the module version recorded in `module-info.class` (`--module-version`).
    #[must_use]
    pub fn module_version(mut self, version: impl Into<String>) -> Self {
        self.module_version = Some(version.into());
        self
    }

    /// Set `ModuleResolution` flags recorded in `module-info.class`.
    #[must_use]
    pub fn module_resolution(mut self, resolution: ModuleResolutionFlags) -> Self {
        self.module_resolution = resolution;
        self
    }

    /// Compute and record SHA-256 `ModuleHashes` for matching dependent modules (`--hash-modules`).
    #[must_use]
    pub fn hash_modules(mut self, pattern: impl Into<String>, module_path: Vec<PathBuf>) -> Self {
        self.hash_modules = Some(HashModulesConfig {
            pattern: pattern.into(),
            module_path,
        });
        self
    }

    /// Preserve leading `/` and `..` path components when normalizing entry names (`-P`).
    #[must_use]
    pub fn preserve_paths(mut self, preserve: bool) -> Self {
        self.preserve_paths = preserve;
        self
    }

    /// Add an in-memory file entry to the base JAR root.
    #[must_use]
    pub fn add_bytes(mut self, entry_name: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        self.push_bytes(entry_name, data, None);
        self
    }

    /// Add an in-memory file entry under `META-INF/versions/<release>/` (multi-release JAR).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRelease`] if `release < 9`.
    pub fn add_bytes_for_release(
        mut self,
        release: u16,
        entry_name: impl Into<String>,
        data: impl Into<Vec<u8>>,
    ) -> Result<Self> {
        validate_release_version(release)?;
        self.push_bytes(entry_name, data, Some(release));
        Ok(self)
    }

    /// Push an in-memory file entry (mutating `&mut self` variant for imperative loops).
    pub fn push_bytes(
        &mut self,
        entry_name: impl Into<String>,
        data: impl Into<Vec<u8>>,
        release: Option<u16>,
    ) {
        let name = normalize_entry_name(&entry_name.into(), false, self.preserve_paths);
        if name.is_empty() {
            return;
        }
        let full_name = apply_release_prefix(&name, release);
        if release.is_some() {
            self.has_release_entries = true;
        }
        self.entries.push(StagedEntry {
            name: full_name,
            is_dir: false,
            data: data.into(),
            last_modified: None,
            release,
            compression: None,
        });
    }

    /// Add an explicit directory entry to the archive.
    #[must_use]
    pub fn add_directory(mut self, dir_name: impl Into<String>) -> Self {
        self.push_directory(dir_name, None);
        self
    }

    /// Push an explicit directory entry (mutating `&mut self`).
    pub fn push_directory(&mut self, dir_name: impl Into<String>, release: Option<u16>) {
        let name = normalize_entry_name(&dir_name.into(), true, self.preserve_paths);
        if name.is_empty() || name == "/" {
            return;
        }
        let full_name = apply_release_prefix(&name, release);
        if release.is_some() {
            self.has_release_entries = true;
        }
        self.entries.push(StagedEntry {
            name: full_name,
            is_dir: true,
            data: Vec::new(),
            last_modified: None,
            release,
            compression: Some(Compression::Stored),
        });
    }

    /// Add a file from disk with a specific archive entry name.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `path` cannot be read.
    pub fn add_file(
        &mut self,
        path: &Path,
        entry_name: &str,
        release: Option<u16>,
    ) -> Result<&mut Self> {
        if let Some(ver) = release {
            validate_release_version(ver)?;
        }
        let data = fs::read(path)?;
        let modified = fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .map(JarTimestamp::from_system_time);
        let name = normalize_entry_name(entry_name, false, self.preserve_paths);
        if !name.is_empty() {
            let full_name = apply_release_prefix(&name, release);
            if release.is_some() {
                self.has_release_entries = true;
            }
            self.entries.push(StagedEntry {
                name: full_name,
                is_dir: false,
                data,
                last_modified: modified,
                release,
                compression: None,
            });
        }
        Ok(self)
    }

    /// Add a file or recursively add a directory from disk, rooted at optional `base_dir` (`-C`).
    ///
    /// Passing `rel_path = "."` with `base_dir = Some(dir)` archives all contents of `dir` at the
    /// JAR root (matching `OpenJDK` `jar -C dir .`).
    ///
    /// # Errors
    ///
    /// Returns an error if the target path does not exist, cannot be read, or `release < 9`.
    pub fn add_path(
        &mut self,
        base_dir: Option<&Path>,
        rel_path: &Path,
        release: Option<u16>,
    ) -> Result<&mut Self> {
        if let Some(ver) = release {
            validate_release_version(ver)?;
        }
        let disk_path = match base_dir {
            Some(base) => base.join(rel_path),
            None => rel_path.to_path_buf(),
        };

        let meta = fs::metadata(&disk_path)?;
        let entry_prefix = path_to_slash_string(rel_path);
        let is_dot = entry_prefix == "." || entry_prefix == "./" || entry_prefix.is_empty();

        if meta.is_dir() {
            let prefix = if is_dot {
                String::new()
            } else {
                normalize_entry_name(&entry_prefix, true, self.preserve_paths)
            };
            if !prefix.is_empty() && prefix != "/" {
                let full_dir = apply_release_prefix(&prefix, release);
                if release.is_some() {
                    self.has_release_entries = true;
                }
                let modified = meta.modified().ok().map(JarTimestamp::from_system_time);
                self.entries.push(StagedEntry {
                    name: full_dir,
                    is_dir: true,
                    data: Vec::new(),
                    last_modified: modified,
                    release,
                    compression: Some(Compression::Stored),
                });
            }
            self.collect_dir_recursive(&disk_path, &prefix, release)?;
        } else {
            let entry_name = if is_dot {
                disk_path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned())
            } else {
                entry_prefix
            };
            self.add_file(&disk_path, &entry_name, release)?;
        }
        Ok(self)
    }

    fn collect_dir_recursive(
        &mut self,
        dir: &Path,
        prefix: &str,
        release: Option<u16>,
    ) -> Result<()> {
        let mut children: Vec<_> =
            fs::read_dir(dir)?.collect::<std::result::Result<Vec<_>, _>>()?;
        children.sort_by_key(fs::DirEntry::file_name);

        for child in children {
            let child_path = child.path();
            let file_name = child.file_name().to_string_lossy().into_owned();
            let entry_rel = if prefix.is_empty() {
                file_name
            } else {
                format!("{prefix}{file_name}")
            };
            let meta = fs::metadata(&child_path)?;
            if meta.is_dir() {
                let dir_entry = normalize_entry_name(&entry_rel, true, self.preserve_paths);
                if !dir_entry.is_empty() {
                    let full_dir = apply_release_prefix(&dir_entry, release);
                    if release.is_some() {
                        self.has_release_entries = true;
                    }
                    let modified = meta.modified().ok().map(JarTimestamp::from_system_time);
                    self.entries.push(StagedEntry {
                        name: full_dir,
                        is_dir: true,
                        data: Vec::new(),
                        last_modified: modified,
                        release,
                        compression: Some(Compression::Stored),
                    });
                }
                let next_prefix = if dir_entry.is_empty() {
                    String::new()
                } else {
                    dir_entry
                };
                self.collect_dir_recursive(&child_path, &next_prefix, release)?;
            } else {
                self.add_file(&child_path, &entry_rel, release)?;
            }
        }
        Ok(())
    }

    /// Build the JAR archive in memory and return both the raw bytes and verbose [`ArchiveEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns an error on conflicting options (e.g. `-e` with a manifest that already declares
    /// `Main-Class`), invalid `module-info.class`, invalid `--hash-modules` pattern, or ZIP
    /// encoding failure.
    #[expect(
        clippy::too_many_lines,
        reason = "sequential JAR creation pipeline (manifest, module-info, entries, zip finalize)"
    )]
    pub fn finish_bytes_with_events(self) -> Result<(Vec<u8>, Vec<ArchiveEvent>)> {
        let default_ts = self.timestamp.unwrap_or_else(JarTimestamp::now);

        // Deduplicate staged entries (later entries win, preserving order of first appearance).
        let mut ordered: IndexMap<String, StagedEntry> = IndexMap::new();
        for entry in self.entries {
            if entry.name.eq_ignore_ascii_case(MANIFEST_ENTRY_NAME) {
                // Manifest is managed explicitly below unless user explicitly supplied one.
                if self.manifest.is_none() && !self.no_manifest && !entry.is_dir {
                    // Preserve user-supplied manifest if passed as a regular file and no -m given.
                    ordered.insert(entry.name.clone(), entry);
                }
                continue;
            }
            ordered.insert(entry.name.clone(), entry);
        }

        // Determine whether this JAR has any versioned entries under META-INF/versions/.
        let has_versioned =
            self.has_release_entries || ordered.keys().any(|k| k.starts_with("META-INF/versions/"));

        // Build final manifest (unless -M / --no-manifest).
        let final_manifest = if self.no_manifest {
            None
        } else {
            let mut mf = Manifest::default_jar();
            if let Some(custom) = &self.manifest {
                if self.strict_main_class_conflict
                    && self.main_class.is_some()
                    && custom.main_class().is_some()
                {
                    return Err(Error::ConflictingOptions(
                        "'e' flag and manifest with the 'Main-Class' attribute cannot be specified together!"
                            .to_string(),
                    ));
                }
                mf.merge(custom);
            } else if let Some(staged_mf) = ordered.shift_remove(MANIFEST_ENTRY_NAME)
                && let Ok(parsed) = Manifest::from_bytes(&staged_mf.data)
            {
                if self.strict_main_class_conflict
                    && self.main_class.is_some()
                    && parsed.main_class().is_some()
                {
                    return Err(Error::ConflictingOptions(
                        "'e' flag and manifest with the 'Main-Class' attribute cannot be specified together!"
                            .to_string(),
                    ));
                }
                mf.merge(&parsed);
            }
            if let Some(main_class) = &self.main_class {
                mf.set_attribute(MAIN_CLASS, main_class.clone());
            }
            if has_versioned {
                mf.set_attribute(MULTI_RELEASE, "true");
            }
            Some(mf)
        };

        // Check if modular options were passed without module-info.class.
        let has_module_info = ordered.contains_key(MODULE_INFO_ENTRY_NAME)
            || ordered.keys().any(|k| is_versioned_module_info(k));
        let requires_modular = self.module_version.is_some()
            || self.hash_modules.is_some()
            || !self.module_resolution.is_empty();
        if requires_modular && !has_module_info {
            return Err(Error::InvalidModule(
                "'--module-version', '--hash-modules', '--do-not-resolve-by-default', and '--warn-if-resolved' require a modular JAR containing module-info.class"
                    .to_string(),
            ));
        }

        // Collect all non-root packages across the archive for ModulePackages.
        let is_mr = has_versioned
            || final_manifest
                .as_ref()
                .is_some_and(Manifest::is_multi_release);
        let packages: BTreeSet<String> = ordered
            .keys()
            .filter_map(|name| package_from_entry_name(name, is_mr, None))
            .collect();

        // Rewrite root module-info.class (and versioned module-info.class entries) if present.
        let root_module_info = if let Some(mut mi_entry) =
            ordered.shift_remove(MODULE_INFO_ENTRY_NAME)
        {
            let computed_hashes = if let Some(cfg) = &self.hash_modules {
                let target_name = module_name_from_bytes(&mi_entry.data)?;
                let hashes = compute_module_hashes(&target_name, &cfg.pattern, &cfg.module_path)?;
                if hashes.hashes.is_empty() {
                    None
                } else {
                    Some(hashes)
                }
            } else {
                None
            };
            let updates = ModuleInfoUpdates {
                version: self.module_version.clone(),
                main_class: self.main_class.clone(),
                packages: packages.clone(),
                resolution: self.module_resolution,
                hashes: computed_hashes,
            };
            mi_entry.data = update_module_info_bytes(&mi_entry.data, &updates)?;
            Some(mi_entry)
        } else {
            None
        };

        // Update any versioned module-info.class entries as well.
        for (name, entry) in &mut ordered {
            if is_versioned_module_info(name) && !entry.is_dir {
                let updates = ModuleInfoUpdates {
                    version: self.module_version.clone(),
                    main_class: self.main_class.clone(),
                    packages: packages.clone(),
                    resolution: self.module_resolution,
                    hashes: None,
                };
                entry.data = update_module_info_bytes(&entry.data, &updates)?;
            }
        }

        // Write final ZIP archive.
        let mut cursor = Cursor::new(Vec::new());
        let mut events = Vec::new();
        let mut emitted_dirs: HashSet<String> = HashSet::new();
        let mut regular_written: Vec<(String, u64, bool)> = Vec::new();

        {
            let mut zip = ZipWriter::new(&mut cursor);

            // 1. META-INF/ and META-INF/MANIFEST.MF first.
            if let Some(mf) = &final_manifest {
                let dir_opts = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .last_modified_time(default_ts.to_zip_datetime());
                zip.add_directory(META_INF_DIR, dir_opts)?;
                emitted_dirs.insert(META_INF_DIR.to_string());

                let mf_bytes = mf.to_bytes();
                let mf_opts = SimpleFileOptions::default()
                    .compression_method(self.compression.to_zip())
                    .last_modified_time(default_ts.to_zip_datetime());
                zip.start_file(MANIFEST_ENTRY_NAME, mf_opts)?;
                zip.write_all(&mf_bytes)?;
                events.push(ArchiveEvent::AddedManifest);
            }

            // 2. Root module-info.class next (matching OpenJDK jar layout).
            if let Some(mi) = &root_module_info {
                let ts = self.timestamp.or(mi.last_modified).unwrap_or(default_ts);
                let method = mi.compression.unwrap_or(self.compression).to_zip();
                let opts = SimpleFileOptions::default()
                    .compression_method(method)
                    .last_modified_time(ts.to_zip_datetime());
                zip.start_file(MODULE_INFO_ENTRY_NAME, opts)?;
                zip.write_all(&mi.data)?;
                events.push(ArchiveEvent::AddedModuleInfo(
                    MODULE_INFO_ENTRY_NAME.to_string(),
                ));
            }

            // 3. Remaining entries (ensuring parent directory entries precede children).
            for (name, entry) in ordered {
                if name == META_INF_DIR && emitted_dirs.contains(META_INF_DIR) {
                    continue;
                }
                let entry_ts = self.timestamp.or(entry.last_modified).unwrap_or(default_ts);

                // Emit missing parent directories.
                for parent in parent_directories(&name) {
                    if emitted_dirs.insert(parent.clone()) {
                        let p_opts = SimpleFileOptions::default()
                            .compression_method(CompressionMethod::Stored)
                            .last_modified_time(entry_ts.to_zip_datetime());
                        zip.add_directory(&parent, p_opts)?;
                        regular_written.push((parent, 0, true));
                    }
                }

                if entry.is_dir {
                    if emitted_dirs.insert(name.clone()) {
                        let d_opts = SimpleFileOptions::default()
                            .compression_method(CompressionMethod::Stored)
                            .last_modified_time(entry_ts.to_zip_datetime());
                        zip.add_directory(&name, d_opts)?;
                        regular_written.push((name, 0, true));
                    }
                } else {
                    let comp = entry.compression.unwrap_or(self.compression);
                    let f_opts = SimpleFileOptions::default()
                        .compression_method(comp.to_zip())
                        .last_modified_time(entry_ts.to_zip_datetime());
                    zip.start_file(&name, f_opts)?;
                    zip.write_all(&entry.data)?;
                    let stored = comp == Compression::Stored;
                    regular_written.push((name, entry.data.len() as u64, stored));
                }
            }

            zip.finish()?;
        }

        let bytes = cursor.into_inner();

        // Populate exact compressed sizes for verbose events.
        if !regular_written.is_empty() {
            let mut reader = ZipArchive::new(Cursor::new(&bytes))?;
            for (name, uncompressed, stored) in regular_written {
                let compressed = reader
                    .by_name(&name)
                    .map_or(uncompressed, |e| e.compressed_size());
                events.push(ArchiveEvent::Adding {
                    name,
                    uncompressed,
                    compressed,
                    stored,
                });
            }
        }

        Ok((bytes, events))
    }

    /// Build the JAR archive in memory and return its raw bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if JAR construction fails.
    pub fn finish_bytes(self) -> Result<Vec<u8>> {
        self.finish_bytes_with_events().map(|(bytes, _)| bytes)
    }

    /// Build the JAR archive and write it to `writer`, returning verbose [`ArchiveEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns an error if JAR construction or writing fails.
    pub fn finish_to_writer<W: Write>(self, mut writer: W) -> Result<Vec<ArchiveEvent>> {
        let (bytes, events) = self.finish_bytes_with_events()?;
        writer.write_all(&bytes)?;
        writer.flush()?;
        Ok(events)
    }

    /// Build the JAR archive and write it to `path` (creating missing parent directories, matching
    /// `OpenJDK` `jar -c -f`).
    ///
    /// # Errors
    ///
    /// Returns an error if JAR construction or filesystem I/O fails.
    pub fn write_to_file(self, path: &Path) -> Result<Vec<ArchiveEvent>> {
        let (bytes, events) = self.finish_bytes_with_events()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
        Ok(events)
    }
}

/// Convenience function to create an in-memory JAR from `(entry_name, bytes)` pairs and an
/// optional `Main-Class`.
///
/// # Errors
///
/// Returns an error if JAR creation fails.
pub fn create_jar_bytes<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    main_class: Option<&str>,
) -> Result<Vec<u8>> {
    let mut builder = JarBuilder::new();
    if let Some(mc) = main_class {
        builder = builder.main_class(mc);
    }
    for (name, bytes) in entries {
        builder.push_bytes(name, bytes.to_vec(), None);
    }
    builder.finish_bytes()
}

/// Convenience function to create a JAR file on disk from input file/directory paths.
///
/// # Errors
///
/// Returns an error if any input path cannot be read or the JAR cannot be written.
pub fn create_jar(
    output: &Path,
    inputs: &[PathBuf],
    main_class: Option<&str>,
) -> Result<Vec<ArchiveEvent>> {
    let mut builder = JarBuilder::new();
    if let Some(mc) = main_class {
        builder = builder.main_class(mc);
    }
    for input in inputs {
        builder.add_path(None, input, None)?;
    }
    builder.write_to_file(output)
}

/// List all entries in a JAR file on disk.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or is not a valid ZIP/JAR archive.
pub fn list_jar(path: &Path) -> Result<Vec<JarEntry>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    read_jar_entries(&mut archive)
}

/// List all entries in raw JAR bytes.
///
/// # Errors
///
/// Returns an error if `bytes` is not a valid ZIP/JAR archive.
pub fn list_jar_bytes(bytes: &[u8]) -> Result<Vec<JarEntry>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    read_jar_entries(&mut archive)
}

/// List all entries from any readable stream (including non-seekable `stdin`).
///
/// # Errors
///
/// Returns an error if reading fails or the stream is not a valid ZIP/JAR archive.
pub fn list_jar_reader<R: Read>(mut reader: R) -> Result<Vec<JarEntry>> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    list_jar_bytes(&bytes)
}

fn read_jar_entries<R: Read + std::io::Seek>(archive: &mut ZipArchive<R>) -> Result<Vec<JarEntry>> {
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        entries.push(JarEntry {
            name: entry.name()?.into_owned(),
            size: entry.size(),
            compressed_size: entry.compressed_size(),
            is_dir: entry.is_dir(),
            compression: Compression::from_zip(entry.compression()),
            last_modified: entry.last_modified(),
            crc32: entry.crc32(),
        });
    }
    Ok(entries)
}

/// Options controlling JAR extraction (`-x` / `--extract`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractOptions {
    /// Destination directory into which entries are extracted (`--dir` / `-C`).
    pub target_dir: PathBuf,
    /// Do not overwrite existing files (`-k` / `--keep-old-files`).
    pub keep_old_files: bool,
    /// Entry name prefixes to extract, with an empty list selecting every entry.
    pub files: Vec<String>,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            target_dir: PathBuf::from("."),
            keep_old_files: false,
            files: Vec::new(),
        }
    }
}

/// Extract a JAR file on disk into `options.target_dir` with strict zip-slip protection.
///
/// # Errors
///
/// Returns [`Error::PathTraversal`] if any extracted entry attempts directory traversal or uses an
/// absolute path, or an I/O / ZIP error on read/write failure.
pub fn extract_jar(path: &Path, options: &ExtractOptions) -> Result<Vec<ArchiveEvent>> {
    let bytes = fs::read(path)?;
    extract_jar_bytes(&bytes, options)
}

/// Extract raw JAR bytes into `options.target_dir` with strict zip-slip protection.
///
/// # Errors
///
/// Returns [`Error::PathTraversal`] if any extracted entry attempts directory traversal or uses an
/// absolute path, or an I/O / ZIP error on read/write failure.
pub fn extract_jar_bytes(bytes: &[u8], options: &ExtractOptions) -> Result<Vec<ArchiveEvent>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    fs::create_dir_all(&options.target_dir)?;
    let mut events = Vec::new();
    let mut buf = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.into_owned();

        if !matches_entry_prefix(&name, &options.files) {
            continue;
        }

        let dest_path = safe_extract_path(&options.target_dir, &name)?;

        if entry.is_dir() {
            fs::create_dir_all(&dest_path)?;
            events.push(ArchiveEvent::CreatedDir(name));
            continue;
        }

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }

        if options.keep_old_files && dest_path.exists() {
            events.push(ArchiveEvent::SkippedExisting(name));
            continue;
        }

        buf.clear();
        entry.read_to_end(&mut buf)?;
        fs::write(&dest_path, &buf)?;

        if entry.compression() == CompressionMethod::Stored {
            events.push(ArchiveEvent::Extracted(name));
        } else {
            events.push(ArchiveEvent::Inflated(name));
        }
    }

    Ok(events)
}

/// Validate an archive entry path against zip-slip / path traversal attacks and resolve its safe
/// destination under `target_dir`.
///
/// # Errors
///
/// Returns [`Error::PathTraversal`] if `entry_name` is absolute, contains `..`, contains `\0` or
/// Windows drive prefixes, or resolves outside `target_dir`.
pub fn safe_extract_path(target_dir: &Path, entry_name: &str) -> Result<PathBuf> {
    if entry_name.is_empty()
        || entry_name.starts_with('/')
        || entry_name.starts_with('\\')
        || entry_name.contains('\0')
    {
        return Err(Error::PathTraversal(entry_name.to_string()));
    }

    let normalized = entry_name.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Error::PathTraversal(entry_name.to_string()));
    }

    // Reject Windows drive prefix like `C:...`
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
    {
        return Err(Error::PathTraversal(entry_name.to_string()));
    }

    let mut out = target_dir.to_path_buf();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(Error::PathTraversal(entry_name.to_string()));
        }
        let seg_path = Path::new(segment);
        for comp in seg_path.components() {
            match comp {
                Component::Normal(part) => out.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(Error::PathTraversal(entry_name.to_string()));
                }
            }
        }
    }
    Ok(out)
}

/// Options for updating an existing JAR archive (`-u` / `--update`).
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "options struct directly represents independent JAR update modifiers"
)]
pub struct UpdateOptions {
    /// Optional manifest to merge into the existing manifest (`-m`).
    pub manifest: Option<Manifest>,
    /// Remove/suppress `META-INF/MANIFEST.MF` (`-M`).
    pub no_manifest: bool,
    /// Optional new `Main-Class` (`-e`).
    pub main_class: Option<String>,
    /// Enforce `OpenJDK` conflict check rejecting `-e` with a manifest that specifies `Main-Class`.
    pub strict_main_class_conflict: bool,
    /// Optional compression override for new/updated entries (`-0`).
    pub compression: Option<Compression>,
    /// Optional reproducible timestamp override (`--date`).
    pub timestamp: Option<JarTimestamp>,
    /// Optional new module version (`--module-version`).
    pub module_version: Option<String>,
    /// Optional `ModuleResolution` flags (`--do-not-resolve-by-default`, `--warn-if-resolved`).
    pub module_resolution: ModuleResolutionFlags,
    /// Optional `--hash-modules` configuration.
    pub hash_modules: Option<HashModulesConfig>,
    /// Preserve leading `/` and `..` when normalizing added entry names (`-P`).
    pub preserve_paths: bool,
    entries: Vec<StagedEntry>,
    has_release_entries: bool,
}

impl UpdateOptions {
    /// Create default update options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage an in-memory file to add or replace in the archive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRelease`] if `release` is `Some(v)` with `v < 9`.
    pub fn add_bytes(
        &mut self,
        entry_name: impl Into<String>,
        data: impl Into<Vec<u8>>,
        release: Option<u16>,
    ) -> Result<&mut Self> {
        if let Some(ver) = release {
            validate_release_version(ver)?;
        }
        let name = normalize_entry_name(&entry_name.into(), false, self.preserve_paths);
        if !name.is_empty() {
            let full_name = apply_release_prefix(&name, release);
            if release.is_some() {
                self.has_release_entries = true;
            }
            self.entries.push(StagedEntry {
                name: full_name,
                is_dir: false,
                data: data.into(),
                last_modified: None,
                release,
                compression: self.compression,
            });
        }
        Ok(self)
    }

    /// Stage a file or directory tree from disk (with optional `-C` base directory and `--release`).
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be read or `release` is invalid.
    pub fn add_path(
        &mut self,
        base_dir: Option<&Path>,
        rel_path: &Path,
        release: Option<u16>,
    ) -> Result<&mut Self> {
        let mut temp = JarBuilder::new().preserve_paths(self.preserve_paths);
        temp.add_path(base_dir, rel_path, release)?;
        if temp.has_release_entries {
            self.has_release_entries = true;
        }
        self.entries.extend(temp.entries);
        Ok(self)
    }
}

/// Update an existing JAR file on disk in place.
///
/// # Errors
///
/// Returns an error if reading, updating, or writing the archive fails.
pub fn update_jar(path: &Path, options: UpdateOptions) -> Result<Vec<ArchiveEvent>> {
    let existing = fs::read(path)?;
    let (updated, events) = update_jar_bytes(&existing, options)?;
    fs::write(path, updated)?;
    Ok(events)
}

/// Update raw JAR bytes according to `options`, returning the updated archive bytes and verbose
/// events.
///
/// # Errors
///
/// Returns an error if `existing_bytes` is not a valid JAR archive or update options conflict.
#[expect(
    clippy::too_many_lines,
    reason = "merges existing archive, manifest, module-info, and staged updates cleanly"
)]
pub fn update_jar_bytes(
    existing_bytes: &[u8],
    options: UpdateOptions,
) -> Result<(Vec<u8>, Vec<ArchiveEvent>)> {
    let mut reader = ZipArchive::new(Cursor::new(existing_bytes))?;
    let default_ts = options.timestamp.unwrap_or_else(JarTimestamp::now);

    let mut existing_manifest: Option<Manifest> = None;
    let mut entries: IndexMap<String, StagedEntry> = IndexMap::new();

    for i in 0..reader.len() {
        let mut entry = reader.by_index(i)?;
        let name = entry.name()?.into_owned();
        let is_dir = entry.is_dir();
        let comp = Compression::from_zip(entry.compression());
        let modified = entry.last_modified().map(JarTimestamp::from_zip_datetime);

        let mut data = Vec::new();
        if !is_dir {
            entry.read_to_end(&mut data)?;
        }

        if name.eq_ignore_ascii_case(MANIFEST_ENTRY_NAME) && !is_dir {
            existing_manifest = Some(Manifest::from_bytes(&data)?);
            continue;
        }
        if name == META_INF_DIR {
            continue;
        }

        entries.insert(
            name.clone(),
            StagedEntry {
                name,
                is_dir,
                data,
                last_modified: modified,
                release: None,
                compression: Some(comp),
            },
        );
    }

    // Track which entries were newly added or replaced (for verbose output).
    let mut touched_names: Vec<String> = Vec::new();
    let existed_module_info = entries.contains_key(MODULE_INFO_ENTRY_NAME);
    let mut added_module_info_entry = false;

    for mut staged in options.entries {
        if staged.name.eq_ignore_ascii_case(MANIFEST_ENTRY_NAME) {
            continue;
        }
        if staged.name == MODULE_INFO_ENTRY_NAME {
            added_module_info_entry = true;
        } else {
            touched_names.push(staged.name.clone());
        }
        if let Some(comp) = options.compression
            && !staged.is_dir
        {
            staged.compression = Some(comp);
        }
        entries.insert(staged.name.clone(), staged);
    }

    let has_versioned =
        options.has_release_entries || entries.keys().any(|k| k.starts_with("META-INF/versions/"));

    // Merge manifest.
    let mut manifest_updated = false;
    let final_manifest = if options.no_manifest {
        None
    } else {
        let mut mf = existing_manifest.unwrap_or_else(Manifest::default_jar);
        if let Some(custom) = &options.manifest {
            if options.strict_main_class_conflict
                && options.main_class.is_some()
                && custom.main_class().is_some()
            {
                return Err(Error::ConflictingOptions(
                    "'e' flag and manifest with the 'Main-Class' attribute cannot be specified together!"
                        .to_string(),
                ));
            }
            mf.merge(custom);
            manifest_updated = true;
        }
        if let Some(mc) = &options.main_class {
            mf.set_attribute(MAIN_CLASS, mc.clone());
            manifest_updated = true;
        }
        if has_versioned && !mf.is_multi_release() {
            mf.set_attribute(MULTI_RELEASE, "true");
            manifest_updated = true;
        }
        Some(mf)
    };

    // Check modular updates.
    let has_module_info = entries.contains_key(MODULE_INFO_ENTRY_NAME)
        || entries.keys().any(|k| is_versioned_module_info(k));
    let wants_module_update = options.module_version.is_some()
        || options.hash_modules.is_some()
        || !options.module_resolution.is_empty();
    if wants_module_update && !has_module_info {
        return Err(Error::InvalidModule(
            "'--module-version', '--hash-modules', '--do-not-resolve-by-default', and '--warn-if-resolved' require a modular JAR containing module-info.class"
                .to_string(),
        ));
    }

    let is_mr = has_versioned
        || final_manifest
            .as_ref()
            .is_some_and(Manifest::is_multi_release);
    let packages: BTreeSet<String> = entries
        .keys()
        .filter_map(|name| package_from_entry_name(name, is_mr, None))
        .collect();

    let mut module_info_event: Option<ArchiveEvent> = None;
    let root_module_info = if let Some(mut mi) = entries.shift_remove(MODULE_INFO_ENTRY_NAME) {
        let should_rewrite = added_module_info_entry
            || wants_module_update
            || options.main_class.is_some()
            || !touched_names.is_empty();
        if should_rewrite {
            let computed_hashes = if let Some(cfg) = &options.hash_modules {
                let target_name = module_name_from_bytes(&mi.data)?;
                let hashes = compute_module_hashes(&target_name, &cfg.pattern, &cfg.module_path)?;
                if hashes.hashes.is_empty() {
                    None
                } else {
                    Some(hashes)
                }
            } else {
                None
            };
            let updates = ModuleInfoUpdates {
                version: options.module_version.clone(),
                main_class: options.main_class.clone(),
                packages: packages.clone(),
                resolution: options.module_resolution,
                hashes: computed_hashes,
            };
            mi.data = update_module_info_bytes(&mi.data, &updates)?;
            module_info_event = Some(if existed_module_info {
                ArchiveEvent::UpdatedModuleInfo(MODULE_INFO_ENTRY_NAME.to_string())
            } else {
                ArchiveEvent::AddedModuleInfo(MODULE_INFO_ENTRY_NAME.to_string())
            });
        }
        Some(mi)
    } else {
        None
    };

    for (name, entry) in &mut entries {
        if is_versioned_module_info(name)
            && !entry.is_dir
            && (wants_module_update || options.main_class.is_some())
        {
            let updates = ModuleInfoUpdates {
                version: options.module_version.clone(),
                main_class: options.main_class.clone(),
                packages: packages.clone(),
                resolution: options.module_resolution,
                hashes: None,
            };
            entry.data = update_module_info_bytes(&entry.data, &updates)?;
        }
    }

    // Write updated ZIP archive.
    let mut cursor = Cursor::new(Vec::new());
    let mut events = Vec::new();
    let mut emitted_dirs: HashSet<String> = HashSet::new();
    let touched_set: HashSet<String> = touched_names.iter().cloned().collect();
    let mut verbose_entries: Vec<(String, u64, bool)> = Vec::new();

    {
        let mut zip = ZipWriter::new(&mut cursor);

        if let Some(mf) = &final_manifest {
            let dir_opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .last_modified_time(default_ts.to_zip_datetime());
            zip.add_directory(META_INF_DIR, dir_opts)?;
            emitted_dirs.insert(META_INF_DIR.to_string());

            let mf_bytes = mf.to_bytes();
            let comp = options.compression.unwrap_or(Compression::Deflated);
            let mf_opts = SimpleFileOptions::default()
                .compression_method(comp.to_zip())
                .last_modified_time(default_ts.to_zip_datetime());
            zip.start_file(MANIFEST_ENTRY_NAME, mf_opts)?;
            zip.write_all(&mf_bytes)?;
            if manifest_updated {
                events.push(ArchiveEvent::UpdatedManifest);
            }
        }

        if let Some(mi) = &root_module_info {
            let ts = options.timestamp.or(mi.last_modified).unwrap_or(default_ts);
            let comp = options
                .compression
                .or(mi.compression)
                .unwrap_or(Compression::Deflated);
            let opts = SimpleFileOptions::default()
                .compression_method(comp.to_zip())
                .last_modified_time(ts.to_zip_datetime());
            zip.start_file(MODULE_INFO_ENTRY_NAME, opts)?;
            zip.write_all(&mi.data)?;
            if let Some(ev) = module_info_event {
                events.push(ev);
            }
        }

        for (name, entry) in entries {
            let entry_ts = options
                .timestamp
                .or(entry.last_modified)
                .unwrap_or(default_ts);

            for parent in parent_directories(&name) {
                if emitted_dirs.insert(parent.clone()) {
                    let p_opts = SimpleFileOptions::default()
                        .compression_method(CompressionMethod::Stored)
                        .last_modified_time(entry_ts.to_zip_datetime());
                    zip.add_directory(&parent, p_opts)?;
                    if touched_set.contains(&name) {
                        verbose_entries.push((parent, 0, true));
                    }
                }
            }

            if entry.is_dir {
                if emitted_dirs.insert(name.clone()) {
                    let d_opts = SimpleFileOptions::default()
                        .compression_method(CompressionMethod::Stored)
                        .last_modified_time(entry_ts.to_zip_datetime());
                    zip.add_directory(&name, d_opts)?;
                    if touched_set.contains(&name) {
                        verbose_entries.push((name, 0, true));
                    }
                }
            } else {
                let comp = entry
                    .compression
                    .or(options.compression)
                    .unwrap_or(Compression::Deflated);
                let f_opts = SimpleFileOptions::default()
                    .compression_method(comp.to_zip())
                    .last_modified_time(entry_ts.to_zip_datetime());
                zip.start_file(&name, f_opts)?;
                zip.write_all(&entry.data)?;
                if touched_set.contains(&name) {
                    verbose_entries.push((
                        name,
                        entry.data.len() as u64,
                        comp == Compression::Stored,
                    ));
                }
            }
        }

        zip.finish()?;
    }

    let bytes = cursor.into_inner();

    if !verbose_entries.is_empty() {
        let mut verify_reader = ZipArchive::new(Cursor::new(&bytes))?;
        for (name, uncompressed, stored) in verbose_entries {
            let compressed = verify_reader
                .by_name(&name)
                .map_or(uncompressed, |e| e.compressed_size());
            events.push(ArchiveEvent::Adding {
                name,
                uncompressed,
                compressed,
                stored,
            });
        }
    }

    Ok((bytes, events))
}

/// Validate a `--release` version number (must be `>= 9`).
///
/// # Errors
///
/// Returns [`Error::InvalidRelease`] if `version < 9`.
pub fn validate_release_version(version: u16) -> Result<u16> {
    if version < JAVA_9.java() {
        return Err(Error::InvalidRelease(version.to_string()));
    }
    Ok(version)
}

fn apply_release_prefix(name: &str, release: Option<u16>) -> String {
    match release {
        Some(ver) => format!("META-INF/versions/{ver}/{name}"),
        None => name.to_string(),
    }
}

fn is_versioned_module_info(name: &str) -> bool {
    name.strip_prefix("META-INF/versions/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(ver, inner)| {
            ver.parse::<u16>().is_ok_and(|v| v >= JAVA_9.java()) && inner == MODULE_INFO_ENTRY_NAME
        })
}

fn normalize_entry_name(raw: &str, is_dir: bool, preserve_paths: bool) -> String {
    let mut name = raw.replace('\\', "/");

    if !preserve_paths {
        // Strip Windows drive letters like `C:/`
        if name.len() >= 2
            && name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && name.as_bytes().get(1) == Some(&b':')
        {
            name = name.get(2..).unwrap_or("").to_string();
        }
        // Strip leading `/` and `./` and `../` components.
        let mut parts: Vec<&str> = Vec::new();
        for seg in name.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        name = parts.join("/");
    }

    if is_dir && !name.is_empty() && !name.ends_with('/') {
        name.push('/');
    }
    name
}

fn path_to_slash_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn parent_directories(entry_name: &str) -> Vec<String> {
    let trimmed = entry_name.trim_end_matches('/');
    let mut dirs = Vec::new();
    let mut acc = String::new();
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() <= 1 {
        return dirs;
    }
    for part in parts.iter().take(parts.len() - 1) {
        if part.is_empty() {
            continue;
        }
        acc.push_str(part);
        acc.push('/');
        dirs.push(acc.clone());
    }
    dirs
}

pub(crate) fn matches_entry_prefix(entry_name: &str, filters: &[String]) -> bool {
    filters.is_empty()
        || filters.iter().any(|filter| {
            if filter.contains('\\') {
                entry_name.starts_with(&filter.replace('\\', "/"))
            } else {
                entry_name.starts_with(filter)
            }
        })
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert expected JAR behavior"
)]
mod tests {
    use super::*;

    #[test]
    fn create_jar_from_disk_preserves_resources_and_reports_missing_inputs() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let temp = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let temp = tempfile::tempdir()?;
        let resources = temp.path().join("images");
        fs::create_dir_all(&resources)?;
        fs::write(resources.join("banner.txt"), b"hello")?;
        let config = temp.path().join("options.cfg");
        fs::write(&config, b"enabled")?;
        let output = temp.path().join("application.jar");
        let events = create_jar(&output, &[resources, config], Some("demo.Main"))?;
        assert!(events.contains(&ArchiveEvent::AddedManifest));
        let bytes = fs::read(&output)?;
        let mut archive = ZipArchive::new(Cursor::new(&bytes))?;
        let names = list_jar(&output)?;
        for (suffix, expected) in [("images/banner.txt", "hello"), ("options.cfg", "enabled")] {
            let entry = names
                .iter()
                .find(|entry| entry.name.ends_with(suffix))
                .expect("resource");
            assert!(!entry.is_dir);
            let mut content = String::new();
            archive.by_name(&entry.name)?.read_to_string(&mut content)?;
            assert_eq!(content, expected);
        }
        let mut manifest = Vec::new();
        archive
            .by_name(MANIFEST_ENTRY_NAME)?
            .read_to_end(&mut manifest)?;
        assert_eq!(
            Manifest::from_bytes(&manifest)?.main_class(),
            Some("demo.Main")
        );
        assert!(create_jar(&output, &[temp.path().join("missing")], None).is_err());
        assert_eq!(fs::read(output)?, bytes);
        Ok(())
    }

    #[test]
    fn test_in_memory_create_list_update_and_reproducible_date() -> Result<()> {
        let ts = JarTimestamp::parse_iso8601("2022-02-12T12:30:00Z")?;
        let jar1 = JarBuilder::new()
            .main_class("com.example.App")
            .timestamp(ts)
            .add_bytes("com/example/App.class", b"class-v1")
            .finish_bytes()?;
        let jar2 = JarBuilder::new()
            .main_class("com.example.App")
            .timestamp(ts)
            .add_bytes("com/example/App.class", b"class-v1")
            .finish_bytes()?;
        assert_eq!(jar1, jar2, "reproducible JAR bytes must be identical");

        let entries = list_jar_bytes(&jar1)?;
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "META-INF/",
                "META-INF/MANIFEST.MF",
                "com/",
                "com/example/",
                "com/example/App.class"
            ]
        );

        let mut update = UpdateOptions::new();
        update.timestamp = Some(ts);
        update.add_bytes("com/example/Extra.txt", b"hello", None)?;
        let (updated, events) = update_jar_bytes(&jar1, update)?;
        assert!(events.iter().any(
            |ev| matches!(ev, ArchiveEvent::Adding { name, .. } if name == "com/example/Extra.txt")
        ));
        let updated_entries = list_jar_bytes(&updated)?;
        assert!(
            updated_entries
                .iter()
                .any(|e| e.name == "com/example/Extra.txt")
        );
        Ok(())
    }

    #[test]
    fn round_trip_versioned_resource_directories_through_a_stream() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let temp = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        fs::create_dir_all(input.join("assets/empty"))?;
        fs::write(input.join("assets/icon.txt"), b"override")?;
        let mut builder = JarBuilder::new()
            .compression(Compression::Stored)
            .add_directory("assets/empty")
            .add_bytes("assets/icon.txt", b"base");
        builder.push_directory("assets/empty", Some(17));
        builder.add_path(Some(&input), Path::new("assets"), Some(17))?;
        let mut bytes = Vec::new();
        let created = builder.finish_to_writer(&mut bytes)?;
        let versioned = "META-INF/versions/17/assets/icon.txt";
        assert!(created.contains(&ArchiveEvent::Adding {
            name: versioned.to_string(),
            uncompressed: 8,
            compressed: 8,
            stored: true,
        }));
        let entries = list_jar_reader(bytes.as_slice())?;
        for dir in ["assets/empty/", "META-INF/versions/17/assets/empty/"] {
            assert_eq!(
                entries.iter().filter(|e| e.is_dir && e.name == dir).count(),
                1
            );
        }
        let archive = temp.path().join("resources.jar");
        fs::write(&archive, bytes)?;
        assert_eq!(entries, list_jar(&archive)?);
        let output = temp.path().join("output");
        let extracted = extract_jar(
            &archive,
            &ExtractOptions {
                target_dir: output.clone(),
                ..Default::default()
            },
        )?;
        assert!(extracted.contains(&ArchiveEvent::Extracted(versioned.to_string())));
        assert!(output.join("META-INF/versions/17/assets/empty").is_dir());
        assert_eq!(fs::read(output.join("assets/icon.txt"))?, b"base");
        assert_eq!(fs::read(output.join(versioned))?, b"override");
        Ok(())
    }

    #[test]
    fn updating_a_multi_release_jar_replaces_only_the_requested_version() -> Result<()> {
        let embedded = b"Manifest-Version: 1.0\r\nMain-Class: demo.Main\r\n\r\nName: data.txt\r\nX-Origin: original\r\n\r\n";
        let bytes = JarBuilder::new()
            .add_bytes(MANIFEST_ENTRY_NAME, embedded.as_slice())
            .add_bytes("data.txt", b"base")
            .add_bytes_for_release(11, "data.txt", b"eleven")?
            .add_bytes_for_release(17, "data.txt", b"seventeen")?
            .finish_bytes()?;
        let mut updated_manifest = Manifest::default_jar();
        updated_manifest.set_section_attribute("data.txt", "X-Updated", "yes");
        let mut update = UpdateOptions {
            manifest: Some(updated_manifest),
            compression: Some(Compression::Stored),
            ..Default::default()
        };
        update.add_bytes("data.txt", b"new eleven", Some(11))?;
        let (updated, events) = update_jar_bytes(&bytes, update)?;
        assert!(events.contains(&ArchiveEvent::UpdatedManifest));
        let mut archive = ZipArchive::new(Cursor::new(updated))?;
        for (path, expected) in [
            ("data.txt", "base"),
            ("META-INF/versions/11/data.txt", "new eleven"),
            ("META-INF/versions/17/data.txt", "seventeen"),
        ] {
            let mut entry = archive.by_name(path)?;
            if path.contains("/11/") {
                assert_eq!(entry.compression(), CompressionMethod::Stored);
            }
            let mut contents = String::new();
            entry.read_to_string(&mut contents)?;
            assert_eq!(contents, expected);
        }
        let mut data = Vec::new();
        archive
            .by_name(MANIFEST_ENTRY_NAME)?
            .read_to_end(&mut data)?;
        let manifest = Manifest::from_bytes(&data)?;
        assert!(manifest.is_multi_release());
        assert_eq!(manifest.main_class(), Some("demo.Main"));
        assert_eq!(
            manifest.section_attribute("data.txt", "X-Origin"),
            Some("original")
        );
        assert_eq!(
            manifest.section_attribute("data.txt", "X-Updated"),
            Some("yes")
        );
        Ok(())
    }

    #[test]
    fn failed_archive_updates_preserve_the_original_file() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("nested").join("app.jar");
        let data = create_jar_bytes([("data.txt", b"keep".as_slice())], Some("demo.Main"))?;
        fs::create_dir_all(dir.path().join("nested"))?;
        fs::write(&path, &data)?;
        let mut manifest = Manifest::default_jar();
        manifest.set_attribute(MAIN_CLASS, "demo.First");
        let conflict = UpdateOptions {
            strict_main_class_conflict: true,
            main_class: Some("demo.Other".to_string()),
            manifest: Some(manifest),
            ..Default::default()
        };
        assert!(matches!(
            update_jar(&path, conflict),
            Err(Error::ConflictingOptions(_))
        ));
        let non_modular = UpdateOptions {
            module_version: Some("2".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            update_jar(&path, non_modular),
            Err(Error::InvalidModule(_))
        ));
        assert_eq!(fs::read(&path)?, data);
        Ok(())
    }

    #[test]
    fn test_zip_slip_protection() {
        let root = Path::new("/tmp/safe_extract");
        assert!(safe_extract_path(root, "../evil.txt").is_err());
        assert!(safe_extract_path(root, "a/../../evil.txt").is_err());
        assert!(safe_extract_path(root, "/etc/passwd").is_err());
        assert!(safe_extract_path(root, "C:\\Windows\\system.ini").is_err());
        assert!(safe_extract_path(root, "a\\..\\..\\evil.txt").is_err());
        assert_eq!(
            safe_extract_path(root, "com/example/Main.class").ok(),
            Some(PathBuf::from("/tmp/safe_extract/com/example/Main.class"))
        );
    }

    #[test]
    fn test_extract_keep_old_files_and_filter() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;
        let jar_bytes = JarBuilder::new()
            .add_bytes("a/one.txt", b"from-jar-1")
            .add_bytes("b/two.txt", b"from-jar-2")
            .finish_bytes()?;

        // Pre-create a/one.txt
        fs::create_dir_all(dir.path().join("a"))?;
        fs::write(dir.path().join("a/one.txt"), b"original")?;

        let opts = ExtractOptions {
            target_dir: dir.path().to_path_buf(),
            keep_old_files: true,
            files: vec!["a".to_string()],
        };
        let events = extract_jar_bytes(&jar_bytes, &opts)?;
        assert!(events.contains(&ArchiveEvent::SkippedExisting("a/one.txt".to_string())));
        assert_eq!(fs::read(dir.path().join("a/one.txt"))?, b"original");
        assert!(!dir.path().join("b/two.txt").exists());
        Ok(())
    }

    fn minimal_module_info(name: &str, reqs: &[&str]) -> Result<Vec<u8>> {
        use ristretto_classfile::attributes::{
            Attribute, ModuleAccessFlags, ModuleAttribute, Requires, RequiresFlags,
        };
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_25};

        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("module-info")?;
        let mod_idx = cp.add_module(name)?;
        let attr_name = cp.add_utf8("Module")?;
        let mut requires = Vec::new();
        for req in reqs {
            let idx = cp.add_module(req)?;
            requires.push(Requires {
                index: idx,
                flags: RequiresFlags::empty(),
                version_index: 0,
            });
        }
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class,
            attributes: vec![Attribute::Module {
                name_index: attr_name,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_idx,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires,
                    exports: vec![],
                    opens: vec![],
                    uses: vec![],
                    provides: vec![],
                }),
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn test_archive_event_display_and_path_helpers() -> Result<()> {
        assert_eq!(
            ArchiveEvent::AddedModuleInfo("module-info.class".to_string()).to_string(),
            "added module-info: module-info.class"
        );
        assert_eq!(
            ArchiveEvent::UpdatedModuleInfo("module-info.class".to_string()).to_string(),
            "updated module-info: module-info.class"
        );
        assert_eq!(
            ArchiveEvent::Adding {
                name: "empty.txt".to_string(),
                uncompressed: 0,
                compressed: 0,
                stored: false,
            }
            .to_string(),
            "adding: empty.txt(in = 0) (out= 0)(deflated 0%)"
        );
        assert_eq!(
            ArchiveEvent::Extracted("stored.txt".to_string()).to_string(),
            "extracted: stored.txt"
        );

        assert_eq!(
            normalize_entry_name("C:/foo/bar.txt", false, false),
            "foo/bar.txt"
        );
        assert_eq!(
            normalize_entry_name("a/b/../c.txt", false, false),
            "a/c.txt"
        );
        assert_eq!(
            normalize_entry_name("../kept.txt", false, true),
            "../kept.txt"
        );
        assert_eq!(parent_directories("/a//b.txt"), vec!["a/".to_string()]);
        assert!(matches_entry_prefix("a/b.txt", &["a\\b".to_string()]));
        assert_eq!(
            safe_extract_path(Path::new("/tmp/r"), "a/./b//c.txt")?,
            PathBuf::from("/tmp/r/a/b/c.txt")
        );

        let no_main = create_jar_bytes([("x.txt", b"x".as_slice())], None)?;
        assert!(list_jar_bytes(&no_main)?.iter().any(|e| e.name == "x.txt"));
        Ok(())
    }

    #[test]
    fn test_jar_builder_edge_cases_conflicts_and_versioned_modules() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        let sample_file = dir.path().join("leaf.txt");
        fs::write(&sample_file, b"leaf")?;

        // Empty/root names ignored, explicit META-INF/ dir deduplicated, add_file with empty name,
        // and add_path on a regular file.
        let mut builder = JarBuilder::new();
        builder.push_bytes("", b"ignored", None);
        builder.push_directory("/", None);
        builder.add_file(&sample_file, "", None)?;
        builder.add_path(Some(dir.path()), Path::new("leaf.txt"), None)?;
        builder = builder.add_directory(META_INF_DIR);
        let (bytes, _) = builder.finish_bytes_with_events()?;
        let entries = list_jar_bytes(&bytes)?;
        assert!(entries.iter().any(|e| e.name == "leaf.txt"));
        assert_eq!(entries.iter().filter(|e| e.name == META_INF_DIR).count(), 1);

        // Empty JAR with no regular entries.
        let (_, empty_events) = JarBuilder::new().finish_bytes_with_events()?;
        assert_eq!(empty_events, vec![ArchiveEvent::AddedManifest]);

        // Staged MANIFEST.MF skipped when no_manifest is set.
        let nomf_bytes = JarBuilder::new()
            .no_manifest(true)
            .add_bytes(MANIFEST_ENTRY_NAME, b"Manifest-Version: 1.0\r\n\r\n")
            .add_bytes("a.txt", b"a")
            .finish_bytes()?;
        assert!(
            !list_jar_bytes(&nomf_bytes)?
                .iter()
                .any(|e| e.name == MANIFEST_ENTRY_NAME)
        );

        // Staged MANIFEST.MF conflicting with -e under strict_main_class_conflict.
        let conflict = JarBuilder::new()
            .strict_main_class_conflict(true)
            .main_class("new.Main")
            .add_bytes(
                MANIFEST_ENTRY_NAME,
                b"Manifest-Version: 1.0\r\nMain-Class: old.Main\r\n\r\n",
            )
            .finish_bytes();
        assert!(matches!(conflict, Err(Error::ConflictingOptions(_))));

        // Modular option without module-info.class fails.
        let non_mod = JarBuilder::new()
            .module_version("1.0")
            .add_bytes("a.txt", b"a")
            .finish_bytes();
        assert!(matches!(non_mod, Err(Error::InvalidModule(_))));

        // Modular JAR with unmatched --hash-modules and versioned module-info.class.
        let mi_base = minimal_module_info("com.base", &[])?;
        let mi_v11 = minimal_module_info("com.base", &[])?;
        let empty_mods = dir.path().join("empty_mods");
        fs::create_dir_all(&empty_mods)?;
        let mod_bytes = JarBuilder::new()
            .module_version("1.0")
            .hash_modules("nomatch.*", vec![empty_mods])
            .add_bytes(MODULE_INFO_ENTRY_NAME, mi_base)
            .add_bytes_for_release(11, MODULE_INFO_ENTRY_NAME, mi_v11)?
            .finish_bytes()?;
        let desc11 = crate::module::describe_module_bytes(&mod_bytes, None, None, Some(11))?;
        assert_eq!(desc11.version.as_deref(), Some("1.0"));
        assert_eq!(desc11.hashes, None);
        Ok(())
    }

    #[test]
    fn test_update_jar_bytes_modular_versioned_hashes_and_directories() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        // 1. UpdateOptions::add_bytes with empty name and invalid release.
        let mut opts_check = UpdateOptions::new();
        opts_check.add_bytes("", b"skip", None)?;
        assert!(opts_check.add_bytes("a.txt", b"x", Some(8)).is_err());

        // 2. Build a raw ZIP without parent dir entries, then update with:
        //    - staged MANIFEST.MF (ignored)
        //    - module-info.class added to non-modular JAR
        //    - main_class
        //    - add_path with release=Some(17) on a nested directory (emits parent dirs + dir)
        let mut raw_cursor = Cursor::new(Vec::new());
        {
            let mut z = ZipWriter::new(&mut raw_cursor);
            let opts = SimpleFileOptions::default();
            z.start_file("existing/old.txt", opts)?;
            z.write_all(b"old")?;
            z.add_directory("existing/", opts)?;
            z.finish()?;
        }
        let raw_base = raw_cursor.into_inner();

        let disk_sub = dir.path().join("sub");
        fs::create_dir_all(disk_sub.join("inner"))?;
        fs::write(disk_sub.join("inner/v17.txt"), b"v17")?;

        let mi_base = minimal_module_info("com.core", &[])?;
        let mut up = UpdateOptions {
            main_class: Some("com.core.Main".to_string()),
            ..UpdateOptions::default()
        };
        up.add_bytes(MANIFEST_ENTRY_NAME, b"Manifest-Version: 1.0\r\n\r\n", None)?;
        up.add_bytes(MODULE_INFO_ENTRY_NAME, mi_base.clone(), None)?;
        up.add_bytes(MODULE_INFO_ENTRY_NAME, mi_base, Some(11))?;
        up.add_path(Some(dir.path()), Path::new("sub"), Some(17))?;

        let (modular_jar, events) = update_jar_bytes(&raw_base, up)?;
        assert!(events.contains(&ArchiveEvent::UpdatedManifest));
        assert!(events.contains(&ArchiveEvent::AddedModuleInfo(
            MODULE_INFO_ENTRY_NAME.to_string()
        )));

        // 3. Manifest-only update on modular JAR (should_rewrite == false, verbose_entries empty).
        let mut extra_mf = Manifest::new();
        extra_mf.set_attribute("X-Note", "kept");
        let (re_jar, re_events) = update_jar_bytes(
            &modular_jar,
            UpdateOptions {
                manifest: Some(extra_mf),
                ..UpdateOptions::default()
            },
        )?;
        assert_eq!(re_events, vec![ArchiveEvent::UpdatedManifest]);

        // 4. Update modular JAR with --hash-modules (both matching a dependent and matching none)
        //    plus versioned module-info.class update and no_manifest=true check.
        let mods_dir = dir.path().join("mods");
        fs::create_dir_all(&mods_dir)?;
        JarBuilder::new()
            .add_bytes(
                MODULE_INFO_ENTRY_NAME,
                minimal_module_info("com.client", &["com.core"])?,
            )
            .write_to_file(&mods_dir.join("client.jar"))?;

        let (hashed_jar, hash_events) = update_jar_bytes(
            &re_jar,
            UpdateOptions {
                module_version: Some("3.0".to_string()),
                hash_modules: Some(HashModulesConfig {
                    pattern: r"com\.client".to_string(),
                    module_path: vec![mods_dir.clone()],
                }),
                ..UpdateOptions::default()
            },
        )?;
        assert!(hash_events.contains(&ArchiveEvent::UpdatedModuleInfo(
            MODULE_INFO_ENTRY_NAME.to_string()
        )));
        let desc = crate::module::describe_module_bytes(&hashed_jar, None, None, None)?;
        assert!(
            desc.hashes
                .as_ref()
                .is_some_and(|h| h.hashes.contains_key("com.client"))
        );
        let desc11 = crate::module::describe_module_bytes(&hashed_jar, None, None, Some(11))?;
        assert_eq!(desc11.version.as_deref(), Some("3.0"));

        // Non-matching hash pattern + no_manifest=true.
        let (nomf_updated, _) = update_jar_bytes(
            &hashed_jar,
            UpdateOptions {
                no_manifest: true,
                hash_modules: Some(HashModulesConfig {
                    pattern: "nomatch".to_string(),
                    module_path: vec![mods_dir],
                }),
                ..UpdateOptions::default()
            },
        )?;
        assert!(
            !list_jar_bytes(&nomf_updated)?
                .iter()
                .any(|e| e.name == MANIFEST_ENTRY_NAME)
        );
        Ok(())
    }
}
