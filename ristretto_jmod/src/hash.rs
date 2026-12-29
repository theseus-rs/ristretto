//! Module dependency graph hashing and `ModuleHashes` recording (`jmod hash` and
//! `jmod create --hash-modules`).
//!
//! Implements the exact `OpenJDK` `ModuleHashes` / `ModuleHashesBuilder` algorithm:
//! - For `.jmod` archives, computes SHA-256 over every non-directory entry under `classes/` sorted
//!   lexicographically by its section-relative path (`classes/` stripped), updating the digest
//!   with each entry's UTF-8 name bytes followed by its uncompressed content bytes.
//! - For modular `.jar` archives, computes SHA-256 over every entry in the archive (including
//!   directory entries, which contribute empty content bytes) sorted lexicographically by name.
//! - Traverses the dependency graph in reverse topological order (base dependencies before leaf
//!   dependents) and records tied hashes in the base modules' `module-info.class`.

use crate::archive::{JmodArchive, OffsetReader};
use crate::builder::OffsetWriter;
use crate::error::{Error, Result};
use crate::module_info::{ModuleDescription, ModuleHashes, ModuleInfoPatch, patch_module_info};
use crate::section::{JMOD_HEADER_LEN, JMOD_MAGIC};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Hash algorithm recorded in `ModuleHashes` by `OpenJDK` `jmod`.
pub const HASH_ALGORITHM: &str = "SHA-256";

/// Options for [`hash_modules`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HashOptions {
    /// Module path directories and/or `.jmod` / `.jar` files.
    pub module_path: Vec<PathBuf>,
    /// Regular expression selecting modules to hash (`--hash-modules`).
    pub hash_modules: String,
    /// When `true`, compute and return hashes without modifying any files on disk.
    pub dry_run: bool,
}

/// Output of [`hash_modules`], mapping each base module name to its recorded [`ModuleHashes`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HashResult {
    /// Map from base module name (sorted) to the [`ModuleHashes`] recorded into it.
    pub recorded: BTreeMap<String, ModuleHashes>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackagedKind {
    Jmod,
    ModularJar,
}

#[derive(Clone, Debug)]
struct DiscoveredModule {
    name: String,
    requires: Vec<String>,
    location: Option<(PathBuf, PackagedKind)>,
}

/// Compute the `OpenJDK` SHA-256 module hash of a `.jmod` archive on disk.
///
/// # Errors
///
/// Returns [`Error::Io`], [`Error::InvalidMagic`], [`Error::UnsupportedVersion`], or
/// [`Error::Zip`] if the archive cannot be read.
pub fn compute_jmod_hash(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let mut archive = JmodArchive::open(path)?;
    archive.compute_module_hash()
}

/// Compute the `OpenJDK` SHA-256 module hash of a modular `.jar` file on disk.
///
/// Matches `jdk.internal.module.ModuleHashes.computeHash` over `JarModuleReader`: every entry in
/// the JAR (including directory entries, whose stream yields zero bytes) is sorted
/// lexicographically by name and hashed as `name_utf8 || content_bytes`.
///
/// # Errors
///
/// Returns [`Error::Io`] or [`Error::Zip`] if the JAR cannot be opened or read.
pub fn compute_modular_jar_hash(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut names: Vec<String> = archive
        .file_names()
        .map(|name| Ok(name?.into_owned()))
        .collect::<Result<Vec<String>>>()?;
    names.sort();

    let mut hasher = Sha256::new();
    let mut buf = Vec::new();
    for name in names {
        hasher.update(name.as_bytes());
        let mut entry = archive.by_name(&name)?;
        if !entry.is_dir() {
            buf.clear();
            entry.read_to_end(&mut buf)?;
            hasher.update(&buf);
        }
    }
    Ok(hasher.finalize().to_vec())
}

/// Compute and (unless `options.dry_run` is `true`) record `ModuleHashes` across packaged modules
/// found on `options.module_path`.
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] if `module_path` is empty, [`Error::InvalidPattern`] if
/// `hash_modules` is not a valid regular expression, [`Error::NoHashesRecorded`] if no matching
/// modules depend on another matching module, or [`Error::Io`] / [`Error::Zip`] /
/// [`Error::ClassFile`] on archive read/write failure.
pub fn hash_modules(options: &HashOptions) -> Result<HashResult> {
    if options.module_path.is_empty() {
        return Err(Error::InvalidOption(
            "--module-path must be specified when hashing modules".to_string(),
        ));
    }
    let regex = Regex::new(&options.hash_modules)
        .map_err(|err| Error::InvalidPattern(format!("{}: {err}", options.hash_modules)))?;

    let modules = discover_modules(&options.module_path)?;

    let candidates: BTreeSet<String> = modules
        .keys()
        .filter(|name| regex.is_match(name))
        .cloned()
        .collect();

    let recorded = compute_graph_hashes(&modules, &candidates, &candidates)?;
    if recorded.is_empty() {
        return Err(Error::NoHashesRecorded(options.hash_modules.clone()));
    }

    if !options.dry_run {
        for (base_name, hashes) in &recorded {
            if let Some(module) = modules.get(base_name)
                && let Some((path, kind)) = &module.location
            {
                update_packaged_module_hashes(path, *kind, hashes)?;
            }
        }
    }

    Ok(HashResult { recorded })
}

/// Compute [`ModuleHashes`] for a module currently being created via `jmod create --hash-modules`.
///
/// Returns `Ok(None)` when no modules on `module_path` match `pattern` and depend on `creating`.
pub(crate) fn compute_hashes_for_create(
    creating: &ModuleDescription,
    module_path: &[PathBuf],
    pattern: &str,
) -> Result<Option<ModuleHashes>> {
    let regex =
        Regex::new(pattern).map_err(|err| Error::InvalidPattern(format!("{pattern}: {err}")))?;

    let mut modules = discover_modules(module_path)?;
    modules.insert(
        creating.name.clone(),
        DiscoveredModule {
            name: creating.name.clone(),
            requires: creating.requires.iter().map(|r| r.name.clone()).collect(),
            location: None,
        },
    );

    let candidates: BTreeSet<String> = modules
        .keys()
        .filter(|name| *name != &creating.name && regex.is_match(name))
        .cloned()
        .collect();

    let mut base_set = BTreeSet::new();
    base_set.insert(creating.name.clone());

    let mut recorded = compute_graph_hashes(&modules, &base_set, &candidates)?;
    Ok(recorded.remove(&creating.name))
}

fn discover_modules(module_path: &[PathBuf]) -> Result<BTreeMap<String, DiscoveredModule>> {
    let mut modules = BTreeMap::new();
    for entry in module_path {
        if !entry.exists() {
            return Err(Error::InvalidOption(format!(
                "path not found: {}",
                entry.display()
            )));
        }
        if entry.is_file() {
            if let Some(discovered) = inspect_packaged_file(entry)? {
                modules.entry(discovered.name.clone()).or_insert(discovered);
            }
        } else if entry.is_dir() {
            let mut children: Vec<PathBuf> = fs::read_dir(entry)?
                .filter_map(|res| res.ok().map(|e| e.path()))
                .collect();
            children.sort();
            for child in children {
                if child.is_file()
                    && let Some(discovered) = inspect_packaged_file(&child)?
                {
                    modules.entry(discovered.name.clone()).or_insert(discovered);
                }
            }
        }
    }
    Ok(modules)
}

fn inspect_packaged_file(path: &Path) -> Result<Option<DiscoveredModule>> {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Ok(None);
    };
    if ext.eq_ignore_ascii_case("jmod") {
        let mut archive = JmodArchive::open(path)?;
        let desc = archive.module_description()?;
        return Ok(Some(DiscoveredModule {
            name: desc.name,
            requires: desc.requires.into_iter().map(|r| r.name).collect(),
            location: Some((path.to_path_buf(), PackagedKind::Jmod)),
        }));
    }
    if ext.eq_ignore_ascii_case("jar") {
        let file = File::open(path)?;
        let mut archive = ZipArchive::new(file)?;
        let module_info = match archive.by_name("module-info.class") {
            Ok(mut entry) => {
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                data
            }
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(err) => return Err(Error::Zip(err)),
        };
        let desc = ModuleDescription::from_bytes(&module_info)?;
        return Ok(Some(DiscoveredModule {
            name: desc.name,
            requires: desc.requires.into_iter().map(|r| r.name).collect(),
            location: Some((path.to_path_buf(), PackagedKind::ModularJar)),
        }));
    }
    Ok(None)
}

/// Core `OpenJDK` `ModuleHashesBuilder.computeHashes` graph traversal:
/// 1. Build dependency graph `G` (`u -> v` when `u` requires `v`) and its transpose `G^T`
///    (`v -> u` when `u` depends on `v`).
/// 2. Order nodes via post-order DFS on `G` so dependencies appear before dependents.
/// 3. For each unvisited node `base` in `base_modules`, find all nodes reachable from `base` in
///    `G^T` that belong to `candidates` (excluding `base`), mark `base` and all those nodes
///    visited, and hash each dependent module.
fn compute_graph_hashes(
    modules: &BTreeMap<String, DiscoveredModule>,
    base_modules: &BTreeSet<String>,
    candidates: &BTreeSet<String>,
) -> Result<BTreeMap<String, ModuleHashes>> {
    let mut deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut rev_deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for (name, module) in modules {
        deps.entry(name.as_str()).or_default();
        rev_deps.entry(name.as_str()).or_default();
        for req in &module.requires {
            if modules.contains_key(req) {
                deps.entry(name.as_str()).or_default().insert(req.as_str());
                rev_deps
                    .entry(req.as_str())
                    .or_default()
                    .insert(name.as_str());
            }
        }
    }

    // Post-order DFS on `deps`: dependencies are appended before their dependents.
    let mut dfs_seen: BTreeSet<&str> = BTreeSet::new();
    let mut ordered_nodes: Vec<&str> = Vec::with_capacity(modules.len());
    for name in modules.keys() {
        post_order_dfs(name.as_str(), &deps, &mut dfs_seen, &mut ordered_nodes);
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut recorded: BTreeMap<String, ModuleHashes> = BTreeMap::new();

    for base in ordered_nodes {
        if !base_modules.contains(base) || visited.contains(base) {
            continue;
        }
        let reachable = reachable_nodes(base, &rev_deps);
        let tied: Vec<&str> = reachable
            .into_iter()
            .filter(|&node| node != base && candidates.contains(node))
            .collect();

        visited.insert(base.to_string());
        for &dep in &tied {
            visited.insert(dep.to_string());
        }

        if tied.is_empty() {
            continue;
        }

        let mut hashes_map = BTreeMap::new();
        for dep_name in tied {
            if let Some(dep_mod) = modules.get(dep_name)
                && let Some((path, kind)) = &dep_mod.location
            {
                let digest = match kind {
                    PackagedKind::Jmod => compute_jmod_hash(path)?,
                    PackagedKind::ModularJar => compute_modular_jar_hash(path)?,
                };
                hashes_map.insert(dep_name.to_string(), digest);
            }
        }
        if !hashes_map.is_empty() {
            recorded.insert(
                base.to_string(),
                ModuleHashes::new(HASH_ALGORITHM, hashes_map),
            );
        }
    }

    Ok(recorded)
}

fn post_order_dfs<'a>(
    node: &'a str,
    graph: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    seen: &mut BTreeSet<&'a str>,
    order: &mut Vec<&'a str>,
) {
    if !seen.insert(node) {
        return;
    }
    if let Some(neighbors) = graph.get(node) {
        for &next in neighbors {
            post_order_dfs(next, graph, seen, order);
        }
    }
    order.push(node);
}

fn reachable_nodes<'a>(
    start: &'a str,
    graph: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if !seen.insert(node) {
            continue;
        }
        if let Some(neighbors) = graph.get(node) {
            for &next in neighbors {
                if !seen.contains(next) {
                    stack.push(next);
                }
            }
        }
    }
    seen
}

fn update_packaged_module_hashes(
    path: &Path,
    kind: PackagedKind,
    hashes: &ModuleHashes,
) -> Result<()> {
    let temp_path = sibling_temp_path(path);
    let result = match kind {
        PackagedKind::Jmod => rewrite_jmod_module_info(path, &temp_path, hashes),
        PackagedKind::ModularJar => rewrite_jar_module_info(path, &temp_path, hashes),
    };
    if let Err(err) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    replace_file(&temp_path, path)?;
    Ok(())
}

fn rewrite_jmod_module_info(src: &Path, dst: &Path, hashes: &ModuleHashes) -> Result<()> {
    let mut in_file = File::open(src)?;
    let mut header = [0u8; JMOD_HEADER_LEN];
    in_file.read_exact(&mut header)?;
    let _ = crate::archive::validate_magic(&header)?;
    let offset_reader = OffsetReader::new(in_file, JMOD_HEADER_LEN as u64)?;
    let mut in_zip = ZipArchive::new(offset_reader)?;

    let mut out_file = File::create(dst)?;
    out_file.seek(SeekFrom::Start(0))?;
    out_file.write_all(&JMOD_MAGIC)?;
    let offset_writer = OffsetWriter::new(out_file, JMOD_HEADER_LEN as u64)?;
    let mut out_zip = ZipWriter::new(offset_writer);

    let patch = ModuleInfoPatch {
        hashes: Some(hashes.clone()),
        ..ModuleInfoPatch::default()
    };

    for idx in 0..in_zip.len() {
        let entry_name = {
            let entry = in_zip.by_index_raw(idx)?;
            entry.name()?.into_owned()
        };
        if entry_name == "classes/module-info.class" {
            let (raw_bytes, method, mtime) = {
                let mut entry = in_zip.by_index(idx)?;
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                (buf, entry.compression(), entry.last_modified())
            };
            let patched = patch_module_info(&raw_bytes, &patch)?;
            let mut opts = SimpleFileOptions::default().compression_method(method);
            if let Some(ts) = mtime {
                opts = opts.last_modified_time(ts);
            }
            out_zip.start_file("classes/module-info.class", opts)?;
            out_zip.write_all(&patched)?;
        } else {
            let raw_entry = in_zip.by_index_raw(idx)?;
            out_zip.raw_copy_file(raw_entry)?;
        }
    }

    let mut finished = out_zip.finish()?.into_inner();
    finished.flush()?;
    Ok(())
}

fn rewrite_jar_module_info(src: &Path, dst: &Path, hashes: &ModuleHashes) -> Result<()> {
    let in_file = File::open(src)?;
    let mut in_zip = ZipArchive::new(in_file)?;

    let out_file = File::create(dst)?;
    let mut out_zip = ZipWriter::new(out_file);

    let patch = ModuleInfoPatch {
        hashes: Some(hashes.clone()),
        ..ModuleInfoPatch::default()
    };

    for idx in 0..in_zip.len() {
        let entry_name = {
            let entry = in_zip.by_index_raw(idx)?;
            entry.name()?.into_owned()
        };
        if entry_name == "module-info.class" {
            let (raw_bytes, method, mtime) = {
                let mut entry = in_zip.by_index(idx)?;
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf)?;
                (buf, entry.compression(), entry.last_modified())
            };
            let patched = patch_module_info(&raw_bytes, &patch)?;
            let method = match method {
                CompressionMethod::Stored => CompressionMethod::Stored,
                _ => CompressionMethod::Deflated,
            };
            let mut opts = SimpleFileOptions::default().compression_method(method);
            if let Some(ts) = mtime {
                opts = opts.last_modified_time(ts);
            }
            out_zip.start_file("module-info.class", opts)?;
            out_zip.write_all(&patched)?;
        } else {
            let raw_entry = in_zip.by_index_raw(idx)?;
            out_zip.raw_copy_file(raw_entry)?;
        }
    }

    let mut finished = out_zip.finish()?;
    finished.flush()?;
    Ok(())
}

fn sibling_temp_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("module");
    #[cfg(target_family = "wasm")]
    let pid = 0u32;
    #[cfg(not(target_family = "wasm"))]
    let pid = std::process::id();
    let temp_name = format!(".{file_name}.{pid}.jmod.tmp");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

fn replace_file(temp: &Path, target: &Path) -> Result<()> {
    match fs::rename(temp, target) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            // On Windows, renaming over an existing file can fail; fall back to copy + remove.
            if cfg!(windows) {
                fs::copy(temp, target)?;
                let _ = fs::remove_file(temp);
                Ok(())
            } else {
                let _ = fs::remove_file(temp);
                Err(Error::Io(rename_err))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reachable_nodes_handles_duplicate_stack_entries() {
        // Triangle graph: a -> b, a -> c, b -> c.
        // Popping 'a' pushes 'b' and 'c' (BTreeSet order: b, then c; wait: stack pops last pushed).
        // Make 'a' point to 'c' and 'b', and 'c' point to 'b' so 'b' is already on the stack when 'c' pushes 'b' again.
        let mut graph: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        graph.insert("a", BTreeSet::from(["b", "c"]));
        graph.insert("c", BTreeSet::from(["b"]));
        graph.insert("b", BTreeSet::new());

        let reached = reachable_nodes("a", &graph);
        assert_eq!(reached, BTreeSet::from(["a", "b", "c"]));
    }

    #[test]
    fn sibling_temp_path_and_replace_file_error_paths() {
        let bare = sibling_temp_path(Path::new("demo.jmod"));
        assert!(bare.to_string_lossy().starts_with(".demo.jmod."));
        assert!(bare.parent().is_some_and(|p| p.as_os_str().is_empty()));

        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();
        let missing_tmp = dir.path().join("does-not-exist.tmp");
        let target = dir.path().join("target.jmod");
        assert!(matches!(
            replace_file(&missing_tmp, &target),
            Err(Error::Io(_))
        ));

        // update_packaged_module_hashes cleans up temp file on rewrite error
        let bad_jmod = dir.path().join("bad.jmod");
        fs::write(&bad_jmod, b"NOT_A_JMOD").unwrap();
        let hashes = ModuleHashes::new(HASH_ALGORITHM, BTreeMap::new());
        assert!(update_packaged_module_hashes(&bad_jmod, PackagedKind::Jmod, &hashes).is_err());

        let bad_jar = dir.path().join("bad.jar");
        fs::write(&bad_jar, b"NOT_A_JAR").unwrap();
        assert!(
            update_packaged_module_hashes(&bad_jar, PackagedKind::ModularJar, &hashes).is_err()
        );
    }
}
