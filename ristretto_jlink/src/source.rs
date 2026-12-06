//! Module discovery and content loading for `.jmod` archives, modular `.jar` files,
//! and exploded module directories.

use crate::error::{Error, Result};
use ristretto_classfile::{JAVA_9, JAVA_25};
use ristretto_jmod::{JmodArchive, JmodSection, ModuleDescription};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;
use zip::ZipArchive;

/// Target Java feature release supported when inspecting multi-release modular `JAR`s.
const TARGET_JAVA_RELEASE: u16 = JAVA_25.java();

/// Storage format of a discovered JPMS module artifact on the module path.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ModuleSourceKind {
    /// Packaged `OpenJDK` `.jmod` archive (`JM\x01\x00` + `ZIP`).
    Jmod,
    /// Modular `.jar` file containing `module-info.class`.
    ModularJar,
    /// Exploded directory containing `module-info.class` and class/resource files.
    Exploded,
}

/// Discovered JPMS module on the module path.
#[derive(Clone, Debug)]
pub struct ModuleSource {
    /// Module name from `module-info.class`.
    pub name: String,
    /// Backing artifact kind (`.jmod`, modular `.jar`, or exploded directory).
    pub kind: ModuleSourceKind,
    /// Filesystem location of the `.jmod`, `.jar`, or exploded module directory.
    pub path: PathBuf,
    /// Decoded `module-info.class` descriptor and `OpenJDK` module attributes.
    pub description: ModuleDescription,
    /// All dotted Java packages contained in this module (used for split-package detection).
    pub packages: BTreeSet<String>,
    /// Whether this modular `JAR` contains JAR signature files (`META-INF/*.SF`, `*.DSA`,
    /// `*.RSA`, `*.EC`).
    pub is_signed: bool,
}

/// Raw entry extracted from a [`ModuleSource`] before plugin transformation.
#[derive(Clone, Debug)]
pub(crate) struct SourceEntry {
    /// Section of the module artifact (`Classes` for `JImage` resources, or non-class JMOD section).
    pub(crate) section: JmodSection,
    /// Section-relative normalized POSIX path (no leading `/`).
    pub(crate) relative_path: String,
    /// Uncompressed entry content bytes.
    pub(crate) data: Vec<u8>,
    /// Optional Unix permission bits (from archive metadata or filesystem).
    pub(crate) unix_mode: Option<u32>,
}

/// Discovered observable module universe from one or more `--module-path` entries.
#[derive(Clone, Debug, Default)]
pub struct ModuleDiscovery {
    /// Explicit JPMS modules indexed by module name (earlier module-path entries shadow later ones).
    pub modules: BTreeMap<String, ModuleSource>,
    /// Non-modular `JAR` files indexed by their derived automatic module name.
    pub automatic_modules: BTreeMap<String, PathBuf>,
}

impl ModuleSource {
    /// Inspect a single `.jmod` file, modular `.jar` file, or exploded module directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be read, does not contain a valid `module-info.class`,
    /// or is not a supported module container.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.is_dir() {
            inspect_exploded_dir(path)
        } else if is_jmod_path(path) {
            inspect_jmod(path)
        } else if is_jar_path(path) {
            match inspect_jar(path)? {
                JarInspection::Modular(source) => Ok(*source),
                JarInspection::Automatic(name) => Err(Error::AutomaticModule {
                    module: name,
                    path: path.to_path_buf(),
                }),
            }
        } else {
            Err(Error::InvalidModule(format!(
                "unsupported module path entry: {}",
                path.display()
            )))
        }
    }

    /// Return the canonical `file://` URI representation used in `jlink --verbose` output.
    #[must_use]
    pub fn location_uri(&self) -> String {
        let abs = fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        let text = abs.to_string_lossy().replace('\\', "/");
        if text.starts_with('/') {
            format!("file://{text}")
        } else {
            format!("file:///{text}")
        }
    }

    /// Load all entries from this module source.
    ///
    /// When `ignore_signing_information` is `false`, signed modular `JAR`s fail with
    /// [`Error::SignedModularJar`]. When `true`, JAR signature files are omitted from the
    /// returned entries.
    pub(crate) fn read_entries(
        &self,
        ignore_signing_information: bool,
    ) -> Result<Vec<SourceEntry>> {
        if self.is_signed && !ignore_signing_information {
            return Err(Error::SignedModularJar(self.path.clone()));
        }
        match self.kind {
            ModuleSourceKind::Jmod => read_jmod_entries(&self.path),
            ModuleSourceKind::ModularJar => {
                read_modular_jar_entries(&self.path, ignore_signing_information)
            }
            ModuleSourceKind::Exploded => read_exploded_entries(&self.path),
        }
    }
}

/// Discover all modules across the given `--module-path` entries in search order.
///
/// Each path element may be:
/// - A directory containing `.jmod` files, modular `.jar` files, or exploded module subdirectories
/// - An exploded module directory itself (containing `module-info.class` directly)
/// - A direct `.jmod` or modular `.jar` file
///
/// Matching `OpenJDK` `ModuleFinder.of(Path...)`:
/// - Duplicate module names within the *same* directory return [`Error::DuplicateModule`].
/// - Earlier module-path entries shadow later entries defining the same module name.
///
/// # Errors
///
/// Returns an error if a module artifact is unreadable or malformed, or if duplicate module names
/// exist inside a single directory on the module path.
pub fn discover_modules(module_paths: &[PathBuf]) -> Result<ModuleDiscovery> {
    let mut discovery = ModuleDiscovery::default();

    for path in module_paths {
        if !path.exists() {
            continue;
        }
        if path.is_dir() {
            // Check if the directory itself is an exploded module.
            if path.join("module-info.class").is_file() {
                let source = inspect_exploded_dir(path)?;
                discovery
                    .modules
                    .entry(source.name.clone())
                    .or_insert(source);
                continue;
            }

            // Otherwise scan direct children of the directory.
            let mut dir_seen: BTreeMap<String, PathBuf> = BTreeMap::new();
            let mut children: Vec<PathBuf> = Vec::new();
            for entry in fs::read_dir(path)? {
                children.push(entry?.path());
            }
            children.sort();

            for child in children {
                if child.is_file() && is_jmod_path(&child) {
                    let source = inspect_jmod(&child)?;
                    record_dir_module(&mut dir_seen, &mut discovery.modules, source)?;
                } else if child.is_file() && is_jar_path(&child) {
                    match inspect_jar(&child)? {
                        JarInspection::Modular(source) => {
                            record_dir_module(&mut dir_seen, &mut discovery.modules, *source)?;
                        }
                        JarInspection::Automatic(auto_name) => {
                            discovery
                                .automatic_modules
                                .entry(auto_name)
                                .or_insert(child);
                        }
                    }
                } else if child.is_dir() && child.join("module-info.class").is_file() {
                    let source = inspect_exploded_dir(&child)?;
                    record_dir_module(&mut dir_seen, &mut discovery.modules, source)?;
                }
            }
        } else if path.is_file() && is_jmod_path(path) {
            let source = inspect_jmod(path)?;
            discovery
                .modules
                .entry(source.name.clone())
                .or_insert(source);
        } else if path.is_file() && is_jar_path(path) {
            match inspect_jar(path)? {
                JarInspection::Modular(source) => {
                    discovery
                        .modules
                        .entry(source.name.clone())
                        .or_insert(*source);
                }
                JarInspection::Automatic(auto_name) => {
                    discovery
                        .automatic_modules
                        .entry(auto_name)
                        .or_insert_with(|| path.clone());
                }
            }
        }
    }

    Ok(discovery)
}

fn record_dir_module(
    dir_seen: &mut BTreeMap<String, PathBuf>,
    modules: &mut BTreeMap<String, ModuleSource>,
    source: ModuleSource,
) -> Result<()> {
    if let Some(first) = dir_seen.get(&source.name) {
        return Err(Error::DuplicateModule {
            module: source.name,
            first: first.clone(),
            second: source.path,
        });
    }
    dir_seen.insert(source.name.clone(), source.path.clone());
    modules.entry(source.name.clone()).or_insert(source);
    Ok(())
}

fn is_jmod_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jmod"))
}

fn is_jar_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
}

fn inspect_jmod(path: &Path) -> Result<ModuleSource> {
    let mut archive = JmodArchive::open(path)?;
    let description = archive.module_description()?;
    let mut packages: BTreeSet<String> = description.packages.iter().cloned().collect();

    for name in archive.entry_names()? {
        if let Some(rel) = name.strip_prefix("classes/")
            && let Some(pkg) = package_from_entry_path(rel)
        {
            packages.insert(pkg);
        }
    }

    Ok(ModuleSource {
        name: description.name.clone(),
        kind: ModuleSourceKind::Jmod,
        path: path.to_path_buf(),
        description,
        packages,
        is_signed: false,
    })
}

enum JarInspection {
    Modular(Box<ModuleSource>),
    Automatic(String),
}

fn inspect_jar(path: &Path) -> Result<JarInspection> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)?;

    let mut is_signed = false;
    let mut manifest_bytes = None;
    let mut names = Vec::with_capacity(zip.len());
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i)?;
        let name = entry.name()?.into_owned();
        if !entry.is_dir() {
            if is_jar_signature_file(&name) {
                is_signed = true;
            }
            names.push(name);
        }
    }

    if zip.index_for_name("META-INF/MANIFEST.MF").is_some() {
        let mut manifest_entry = zip.by_name("META-INF/MANIFEST.MF")?;
        let mut buf = Vec::new();
        manifest_entry.read_to_end(&mut buf)?;
        manifest_bytes = Some(buf);
    }

    let is_multi_release = manifest_bytes
        .as_deref()
        .is_some_and(manifest_is_multi_release);

    // Resolve module-info.class (checking multi-release versions up to TARGET_JAVA_RELEASE).
    let module_info_entry = find_jar_module_info(&names, is_multi_release);
    let Some(mi_name) = module_info_entry else {
        let auto_name = derive_automatic_module_name(path, manifest_bytes.as_deref());
        return Ok(JarInspection::Automatic(auto_name));
    };

    let mut mi_file = zip.by_name(&mi_name)?;
    let mut mi_bytes = Vec::new();
    mi_file.read_to_end(&mut mi_bytes)?;
    drop(mi_file);

    let description = ModuleDescription::from_bytes(&mi_bytes)?;
    let mut packages: BTreeSet<String> = description.packages.iter().cloned().collect();

    for name in &names {
        let effective = strip_mr_prefix_if_applicable(name, is_multi_release);
        if let Some(rel) = effective
            && let Some(pkg) = package_from_entry_path(rel)
        {
            packages.insert(pkg);
        }
    }

    Ok(JarInspection::Modular(Box::new(ModuleSource {
        name: description.name.clone(),
        kind: ModuleSourceKind::ModularJar,
        path: path.to_path_buf(),
        description,
        packages,
        is_signed,
    })))
}

fn inspect_exploded_dir(path: &Path) -> Result<ModuleSource> {
    let mi_path = path.join("module-info.class");
    let mi_bytes = fs::read(&mi_path).map_err(|_| {
        Error::InvalidModule(format!(
            "exploded module directory missing module-info.class: {}",
            path.display()
        ))
    })?;
    let description = ModuleDescription::from_bytes(&mi_bytes)?;
    let mut packages: BTreeSet<String> = description.packages.iter().cloned().collect();

    for entry in WalkDir::new(path) {
        let entry = entry.map_err(|err| Error::Io(err.into()))?;
        if entry.file_type().is_dir() || !entry.path().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(path)
            .map_err(|err| Error::InvalidEntryPath(err.to_string()))?;
        let rel_str = path_to_posix(rel)?;
        if let Some(pkg) = package_from_entry_path(&rel_str) {
            packages.insert(pkg);
        }
    }

    Ok(ModuleSource {
        name: description.name.clone(),
        kind: ModuleSourceKind::Exploded,
        path: path.to_path_buf(),
        description,
        packages,
        is_signed: false,
    })
}

fn read_jmod_entries(path: &Path) -> Result<Vec<SourceEntry>> {
    let mut archive = JmodArchive::open(path)?;
    let meta_entries = archive.entries()?;
    let mut out = Vec::with_capacity(meta_entries.len());

    for entry in meta_entries {
        if entry.is_dir {
            continue;
        }
        validate_safe_relative_path(&entry.name)?;
        let data = archive.read_entry(&entry.full_name)?;
        out.push(SourceEntry {
            section: entry.section,
            relative_path: entry.name,
            data,
            unix_mode: entry.unix_mode,
        });
    }

    Ok(out)
}

fn read_modular_jar_entries(
    path: &Path,
    ignore_signing_information: bool,
) -> Result<Vec<SourceEntry>> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)?;

    let is_multi_release = if zip.index_for_name("META-INF/MANIFEST.MF").is_some() {
        let mut mf = zip.by_name("META-INF/MANIFEST.MF")?;
        let mut buf = Vec::new();
        mf.read_to_end(&mut buf)?;
        manifest_is_multi_release(&buf)
    } else {
        false
    };

    // Map effective relative path -> (version_priority, zip_index) so multi-release overrides
    // cleanly shadow base entries while preserving deterministic order.
    let mut selected: BTreeMap<String, (u16, usize)> = BTreeMap::new();
    for idx in 0..zip.len() {
        let entry = zip.by_index_raw(idx)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name()?.into_owned();
        drop(entry);

        if ignore_signing_information && is_jar_signature_file(&raw_name) {
            continue;
        }

        if is_multi_release && let Some((ver, inner)) = parse_mr_entry(&raw_name) {
            if ver <= TARGET_JAVA_RELEASE && !inner.is_empty() {
                validate_safe_relative_path(inner)?;
                let entry_slot = selected.entry(inner.to_string()).or_insert((ver, idx));
                if ver > entry_slot.0 {
                    *entry_slot = (ver, idx);
                }
            }
            continue;
        }

        validate_safe_relative_path(&raw_name)?;
        selected.entry(raw_name).or_insert((0, idx));
    }

    let mut out = Vec::with_capacity(selected.len());
    for (relative_path, (_, idx)) in selected {
        let mut file = zip.by_index(idx)?;
        let cap = usize::try_from(file.size()).unwrap_or(0);
        let mut data = Vec::with_capacity(cap);
        file.read_to_end(&mut data)?;
        out.push(SourceEntry {
            section: JmodSection::Classes,
            relative_path,
            data,
            unix_mode: None,
        });
    }

    Ok(out)
}

fn read_exploded_entries(path: &Path) -> Result<Vec<SourceEntry>> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(path) {
        let entry = entry.map_err(|err| Error::Io(err.into()))?;
        if entry.file_type().is_dir() || !entry.path().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(path)
            .map_err(|err| Error::InvalidEntryPath(err.to_string()))?;
        let rel_str = path_to_posix(rel)?;
        validate_safe_relative_path(&rel_str)?;
        files.push((rel_str, entry.into_path()));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(files.len());
    for (relative_path, full_path) in files {
        let data = fs::read(&full_path)?;
        out.push(SourceEntry {
            section: JmodSection::Classes,
            relative_path,
            data,
            unix_mode: None,
        });
    }
    Ok(out)
}

/// Extract a dotted Java package name from a `classes/`-relative entry path, ignoring root-level
/// files (such as `module-info.class`) and `META-INF/...`.
pub(crate) fn package_from_entry_path(rel_path: &str) -> Option<String> {
    if rel_path.starts_with("META-INF/") || rel_path == "META-INF" {
        return None;
    }
    let (dir, file_name) = rel_path.rsplit_once('/')?;
    if dir.is_empty() || file_name.is_empty() {
        return None;
    }
    // Only consider valid Java identifier segments for packages (avoiding non-package resource
    // directories such as `META-INF` or dot-prefixed hidden directories).
    if dir.split('/').any(|seg| !is_valid_package_segment(seg)) {
        return None;
    }
    Some(dir.replace('/', "."))
}

fn is_valid_package_segment(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
}

/// Return `true` if `name` is a JAR signature metadata file under `META-INF/`.
pub(crate) fn is_jar_signature_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let Some(rest) = upper.strip_prefix("META-INF/") else {
        return false;
    };
    if rest.contains('/') {
        return false;
    }
    let has_sig_ext = Path::new(rest).extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("SF")
            || ext.eq_ignore_ascii_case("DSA")
            || ext.eq_ignore_ascii_case("RSA")
            || ext.eq_ignore_ascii_case("EC")
    });
    has_sig_ext || rest.starts_with("SIG-")
}

fn manifest_is_multi_release(manifest: &[u8]) -> bool {
    let text = String::from_utf8_lossy(manifest);
    text.lines().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.trim().eq_ignore_ascii_case("Multi-Release")
                && value.trim().eq_ignore_ascii_case("true")
        })
    })
}

fn parse_mr_entry(name: &str) -> Option<(u16, &str)> {
    let rest = name.strip_prefix("META-INF/versions/")?;
    let (ver_str, inner) = rest.split_once('/')?;
    let version = ver_str.parse::<u16>().ok()?;
    if version < JAVA_9.java() {
        return None;
    }
    Some((version, inner))
}

fn strip_mr_prefix_if_applicable(name: &str, is_multi_release: bool) -> Option<&str> {
    if is_multi_release && let Some((ver, inner)) = parse_mr_entry(name) {
        return (ver <= TARGET_JAVA_RELEASE).then_some(inner);
    }
    Some(name)
}

fn find_jar_module_info(names: &[String], is_multi_release: bool) -> Option<String> {
    let mut best: Option<(u16, &str)> = None;
    for name in names {
        if name == "module-info.class" {
            if best.is_none() {
                best = Some((0, name.as_str()));
            }
        } else if is_multi_release
            && let Some((ver, inner)) = parse_mr_entry(name)
            && inner == "module-info.class"
            && ver <= TARGET_JAVA_RELEASE
            && best.is_none_or(|(prev, _)| ver > prev)
        {
            best = Some((ver, name.as_str()));
        }
    }
    best.map(|(_, s)| s.to_string())
}

fn derive_automatic_module_name(path: &Path, manifest: Option<&[u8]>) -> String {
    if let Some(bytes) = manifest {
        let text = String::from_utf8_lossy(bytes);
        for line in text.lines() {
            if let Some((key, val)) = line.split_once(':')
                && key.trim().eq_ignore_ascii_case("Automatic-Module-Name")
            {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");
    // Strip trailing `-<digit>...` version suffix per JPMS automatic module derivation.
    let base = stem
        .find('-')
        .and_then(|pos| {
            let after = stem.get(pos + 1..)?;
            if after.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                stem.get(..pos)
            } else {
                None
            }
        })
        .unwrap_or(stem);

    let mut out = String::with_capacity(base.len());
    let mut last_dot = true;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dot = false;
        } else if !last_dot {
            out.push('.');
            last_dot = true;
        }
    }
    out.trim_matches('.').to_string()
}

/// Validate that a relative entry path contains no path traversal (`..`), root prefix, or NUL.
pub(crate) fn validate_safe_relative_path(rel: &str) -> Result<()> {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\0') {
        return Err(Error::InvalidEntryPath(rel.to_string()));
    }
    for segment in rel.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(Error::InvalidEntryPath(rel.to_string()));
        }
    }
    Ok(())
}

fn path_to_posix(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| Error::InvalidEntryPath(path.display().to_string()))?;
                parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::InvalidEntryPath(path.display().to_string()));
            }
        }
    }
    Ok(parts.join("/"))
}
