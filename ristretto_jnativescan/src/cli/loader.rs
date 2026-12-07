//! Filesystem, JAR, multi-release JAR, manifest `Class-Path`, directory, and JPMS module-path
//! source loader for the `jnativescan` CLI.

use crate::error::{Error, Result};
use crate::module_info::{ModuleDescriptor, derive_automatic_module_name, resolve_modules};
use crate::scanner::SourceInput;
use ristretto_classfile::ClassFile;
use ristretto_jar::{MANIFEST_ENTRY_NAME, Manifest};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// Minimum Java feature release supporting multi-release JAR `META-INF/versions/` overlays.
const MULTI_RELEASE_MIN_VERSION: u16 = 9;

/// Parsed manifest and effective class payloads extracted from a JAR archive.
struct JarContents {
    manifest: Option<Manifest>,
    classes: BTreeMap<String, Vec<u8>>,
}

/// Discovered module on `--module-path` prior to graph resolution.
#[derive(Debug)]
struct DiscoveredModule {
    descriptor: ModuleDescriptor,
    source: SourceInput,
}

/// Load all class file sources specified by `--class-path`, `--module-path`, and `--add-modules`.
pub(crate) fn load_sources(
    class_paths: &[PathBuf],
    module_paths: &[PathBuf],
    add_modules: &[String],
    release: u16,
) -> Result<Vec<SourceInput>> {
    let mut sources = load_class_path_sources(class_paths, release)?;

    if !add_modules.is_empty() || !module_paths.is_empty() {
        let mut discovered: BTreeMap<String, DiscoveredModule> = BTreeMap::new();
        for entry in module_paths {
            discover_module_path_entry(entry, release, &mut discovered)?;
        }

        let descriptors: BTreeMap<String, ModuleDescriptor> = discovered
            .iter()
            .map(|(name, module)| (name.clone(), module.descriptor.clone()))
            .collect();
        let resolved_names = resolve_modules(&descriptors, add_modules)?;

        for name in resolved_names {
            if let Some(module) = discovered.remove(&name) {
                sources.push(module.source);
            }
        }
    }

    Ok(sources)
}

/// Load all `--class-path` entries, recursively expanding JAR `Class-Path:` manifest attributes
/// matching `OpenJDK` 25 `JNativeScanTask.findAllClassPathJars`.
fn load_class_path_sources(class_paths: &[PathBuf], release: u16) -> Result<Vec<SourceInput>> {
    let mut sources = Vec::new();
    let mut visited_jars: BTreeSet<PathBuf> = BTreeSet::new();

    for entry in class_paths {
        if is_jar_file(entry) {
            let mut queue: VecDeque<PathBuf> = VecDeque::new();
            queue.push_back(entry.clone());

            while let Some(jar_path) = queue.pop_front() {
                let dedup_key = std::path::absolute(&jar_path).unwrap_or_else(|_| jar_path.clone());
                if !visited_jars.insert(dedup_key) {
                    continue;
                }

                let JarContents { manifest, classes } = read_jar_entries(&jar_path, release)?;
                if let Some(mf) = &manifest {
                    let parent = jar_path.parent();
                    for cp_rel in mf.class_path() {
                        if cp_rel.is_empty() {
                            continue;
                        }
                        let rel = super::normalize_cli_path(cp_rel);
                        let resolved = match parent {
                            Some(dir) if !dir.as_os_str().is_empty() => dir.join(rel),
                            _ => rel,
                        };
                        if !resolved.exists() {
                            continue;
                        }
                        if is_jar_file(&resolved) {
                            queue.push_back(resolved);
                        } else if resolved.is_dir() {
                            let dir_classes = read_directory_classes(&resolved)?;
                            sources.push(SourceInput::unnamed(
                                resolved.display().to_string(),
                                dir_classes,
                            ));
                        }
                    }
                }

                let class_files: Vec<Vec<u8>> = classes.into_values().collect();
                sources.push(SourceInput::unnamed(
                    jar_path.display().to_string(),
                    class_files,
                ));
            }
        } else if entry.is_dir() {
            let class_files = read_directory_classes(entry)?;
            sources.push(SourceInput::unnamed(
                entry.display().to_string(),
                class_files,
            ));
        } else {
            return Err(Error::InvalidClassPath(entry.display().to_string()));
        }
    }

    Ok(sources)
}

/// Return `true` if `path` is an existing regular `.jar` file (matching
/// `JNativeScanTask.isJarFile`).
fn is_jar_file(path: &Path) -> bool {
    path.exists()
        && path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
}

/// Recursively collect all `.class` files in a directory.
fn read_directory_classes(dir: &Path) -> Result<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    collect_class_paths(dir, &mut paths)?;
    paths.sort();

    let mut class_files = Vec::with_capacity(paths.len());
    for path in paths {
        class_files.push(fs::read(&path)?);
    }
    Ok(class_files)
}

fn collect_class_paths(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_class_paths(&path, out)?;
        } else if path.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Read the manifest (if any) and effective `.class` entries (relative logical name -> raw bytes)
/// from a JAR file, applying multi-release version overlay for `release`.
fn read_jar_entries(jar_path: &Path, release: u16) -> Result<JarContents> {
    let file = File::open(jar_path)?;
    let mut zip = ZipArchive::new(file).map_err(|e| {
        Error::Archive(format!(
            "Failed to read jar file {}: {e}",
            jar_path.display()
        ))
    })?;

    let manifest = read_manifest(&mut zip);
    let is_multi_release = manifest.as_ref().is_some_and(Manifest::is_multi_release);

    let mut selected: BTreeMap<String, (u16, Vec<u8>)> = BTreeMap::new();

    for idx in 0..zip.len() {
        let mut entry = zip.by_index(idx).map_err(|e| {
            Error::Archive(format!(
                "Failed to read entry in jar file {}: {e}",
                jar_path.display()
            ))
        })?;
        if entry.is_dir() {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        let name = name.into_owned();
        if !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
        {
            continue;
        }

        if let Some(version_rest) = name.strip_prefix("META-INF/versions/") {
            if !is_multi_release || release < MULTI_RELEASE_MIN_VERSION {
                continue;
            }
            let Some((ver_str, rel_class)) = version_rest.split_once('/') else {
                continue;
            };
            let Ok(entry_version) = ver_str.parse::<u16>() else {
                continue;
            };
            if entry_version < MULTI_RELEASE_MIN_VERSION
                || entry_version > release
                || rel_class.is_empty()
            {
                continue;
            }
            let should_replace = selected
                .get(rel_class)
                .is_none_or(|(prev_ver, _)| entry_version >= *prev_ver);
            if should_replace {
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                entry.read_to_end(&mut bytes)?;
                selected.insert(rel_class.to_string(), (entry_version, bytes));
            }
        } else if !name.starts_with("META-INF/")
            && let std::collections::btree_map::Entry::Vacant(slot) = selected.entry(name)
        {
            let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
            entry.read_to_end(&mut bytes)?;
            slot.insert((0, bytes));
        }
    }

    let classes = selected
        .into_iter()
        .map(|(name, (_, bytes))| (name, bytes))
        .collect();
    Ok(JarContents { manifest, classes })
}

fn read_manifest(zip: &mut ZipArchive<File>) -> Option<Manifest> {
    let mut bytes = Vec::new();
    let mut entry = zip.by_name(MANIFEST_ENTRY_NAME).ok()?;
    entry.read_to_end(&mut bytes).ok()?;
    Manifest::from_bytes(&bytes).ok()
}

/// Read service interface names from `META-INF/services/<service>` entries inside a JAR.
fn read_jar_services(jar_path: &Path) -> BTreeSet<String> {
    let Ok(file) = File::open(jar_path) else {
        return BTreeSet::new();
    };
    let Ok(mut zip) = ZipArchive::new(file) else {
        return BTreeSet::new();
    };
    let mut services = BTreeSet::new();
    for idx in 0..zip.len() {
        let Ok(entry) = zip.by_index(idx) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        if let Some(svc) = name.strip_prefix("META-INF/services/")
            && !svc.is_empty()
            && !svc.contains('/')
        {
            services.insert(svc.to_string());
        }
    }
    services
}

/// Discover modules from a single `--module-path` entry (modular/automatic JAR, exploded module
/// directory, or directory of modules).
fn discover_module_path_entry(
    entry: &Path,
    release: u16,
    discovered: &mut BTreeMap<String, DiscoveredModule>,
) -> Result<()> {
    if !entry.exists() {
        return Ok(());
    }

    if is_jar_file(entry) {
        let module = load_module_jar(entry, release)?;
        discovered
            .entry(module.descriptor.name.clone())
            .or_insert(module);
        return Ok(());
    }

    if entry.is_dir() {
        if entry.join("module-info.class").is_file() {
            let module = load_exploded_module(entry)?;
            discovered
                .entry(module.descriptor.name.clone())
                .or_insert(module);
            return Ok(());
        }

        let mut children: Vec<PathBuf> = fs::read_dir(entry)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .collect();
        children.sort();

        for child in children {
            if is_jar_file(&child) {
                let module = load_module_jar(&child, release)?;
                discovered
                    .entry(module.descriptor.name.clone())
                    .or_insert(module);
            } else if child.is_dir() && child.join("module-info.class").is_file() {
                let module = load_exploded_module(&child)?;
                discovered
                    .entry(module.descriptor.name.clone())
                    .or_insert(module);
            }
        }
    }

    Ok(())
}

/// Load a modular or automatic JAR from `--module-path`.
fn load_module_jar(jar_path: &Path, release: u16) -> Result<DiscoveredModule> {
    let abs_path = std::path::absolute(jar_path).unwrap_or_else(|_| jar_path.to_path_buf());
    let JarContents {
        manifest,
        classes: mut entries,
    } = read_jar_entries(jar_path, release)?;

    let descriptor = if let Some(mod_info_bytes) = entries.remove("module-info.class") {
        let cf = ClassFile::from_slice(&mod_info_bytes)?;
        ModuleDescriptor::from_class_file(&cf)?.ok_or_else(|| {
            Error::InvalidModule(format!(
                "Invalid module-info.class in {}",
                abs_path.display()
            ))
        })?
    } else {
        // Automatic module: JPMS forbids classes in the top-level (unnamed) package.
        if let Some(top_level) = entries.keys().find(|name| !name.contains('/')) {
            return Err(Error::InvalidModule(format!(
                "Unable to derive module descriptor for {}: {top_level} found in top-level directory (unnamed package not allowed in module)",
                abs_path.display()
            )));
        }
        let file_name = jar_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("module.jar");
        let auto_name = derive_automatic_module_name(
            file_name,
            manifest.as_ref().and_then(Manifest::automatic_module_name),
        );
        let provides = read_jar_services(jar_path);
        ModuleDescriptor {
            name: auto_name,
            is_automatic: true,
            requires: Vec::new(),
            uses: BTreeSet::new(),
            provides,
        }
    };

    let class_files: Vec<Vec<u8>> = entries.into_values().collect();
    let source = SourceInput::new(
        abs_path.display().to_string(),
        descriptor.name.clone(),
        class_files,
    );
    Ok(DiscoveredModule { descriptor, source })
}

/// Load an exploded module directory (containing `module-info.class`) from `--module-path`.
fn load_exploded_module(dir: &Path) -> Result<DiscoveredModule> {
    let abs_path = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mod_info_bytes = fs::read(dir.join("module-info.class"))?;
    let cf = ClassFile::from_slice(&mod_info_bytes)?;
    let descriptor = ModuleDescriptor::from_class_file(&cf)?.ok_or_else(|| {
        Error::InvalidModule(format!(
            "Invalid module-info.class in {}",
            abs_path.display()
        ))
    })?;

    let class_files = read_directory_classes(dir)?;
    let source = SourceInput::new(
        abs_path.display().to_string(),
        descriptor.name.clone(),
        class_files,
    );
    Ok(DiscoveredModule { descriptor, source })
}
