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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        Attribute, ModuleAccessFlags, ModuleAttribute, Requires, RequiresFlags,
    };
    use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_25, Method, MethodAccessFlags};
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn make_native_bytes(internal_name: &str) -> Vec<u8> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class(internal_name).unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let m_name = cp.add_utf8("op").unwrap();
        let m_desc = cp.add_utf8("()V").unwrap();
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: Vec::new(),
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes).unwrap();
        bytes
    }

    fn make_module_info_bytes(name: &str, uses: &[&str]) -> Vec<u8> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("module-info").unwrap();
        let mod_attr = cp.add_utf8("Module").unwrap();
        let mod_name = cp.add_module(name).unwrap();
        let req_base = cp.add_module("java.base").unwrap();
        let uses_indices: Vec<u16> = uses.iter().map(|u| cp.add_class(*u).unwrap()).collect();
        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class: this_cls,
            attributes: vec![Attribute::Module {
                name_index: mod_attr,
                module: Box::new(ModuleAttribute {
                    module_name_index: mod_name,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires: vec![Requires {
                        index: req_base,
                        flags: RequiresFlags::MANDATED,
                        version_index: 0,
                    }],
                    exports: Vec::new(),
                    opens: Vec::new(),
                    uses: uses_indices,
                    provides: Vec::new(),
                }),
            }],
            ..ClassFile::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes).unwrap();
        bytes
    }

    fn write_zip(path: &Path, entries: &[(&str, Option<&[u8]>)]) {
        let file = File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for &(name, data) in entries {
            if let Some(bytes) = data {
                zip.start_file(name, opts).unwrap();
                zip.write_all(bytes).unwrap();
            } else {
                zip.add_directory(name, opts).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    fn replace_bytes_all(buf: &mut [u8], needle: &[u8], replacement: &[u8]) {
        let len = needle.len();
        let mut i = 0;
        while i + len <= buf.len() {
            if buf.get(i..i + len) == Some(needle) {
                if let Some(slot) = buf.get_mut(i..i + len) {
                    slot.copy_from_slice(replacement);
                }
                i += len;
            } else {
                i += 1;
            }
        }
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            tempfile::tempdir_in("/tmp")
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    fn test_manifest_classpath_dir_missing_non_jar_and_jar_errors() {
        let dir = create_tempdir().unwrap();
        let cls = make_native_bytes("pkg/Demo");

        // Directory referenced by Class-Path manifest containing both .class and non-.class files
        let cp_dir = dir.path().join("extra_classes");
        fs::create_dir_all(cp_dir.join("pkg")).unwrap();
        fs::write(cp_dir.join("pkg/Demo.class"), &cls).unwrap();
        fs::write(cp_dir.join("notes.txt"), "ignore").unwrap();

        // Existing non-jar file referenced by Class-Path
        fs::write(dir.path().join("readme.txt"), "not a jar").unwrap();

        let main_jar = dir.path().join("main.jar");
        write_zip(
            &main_jar,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    Some(b"Manifest-Version: 1.0\nClass-Path: missing.jar extra_classes readme.txt\n"),
                ),
                ("pkg/Demo.class", Some(&cls)),
            ],
        );

        let sources = load_sources(&[main_jar], &[], &[], 25).unwrap();
        assert_eq!(sources.len(), 2);

        // Corrupt JAR file -> Error::Archive
        let corrupt = dir.path().join("corrupt.jar");
        fs::write(&corrupt, b"not a zip").unwrap();
        assert!(matches!(
            read_jar_entries(&corrupt, 25),
            Err(Error::Archive(_))
        ));

        // Corrupted local header -> zip.by_index fails with Error::Archive
        let valid_jar = dir.path().join("valid.jar");
        write_zip(
            &valid_jar,
            &[("pkg/Demo.class", Some(&cls)), ("CCCC", Some(b"raw"))],
        );
        let mut bad_hdr = fs::read(&valid_jar).unwrap();
        if let Some(magic) = bad_hdr.get_mut(..4) {
            magic.copy_from_slice(b"XXXX");
        }
        let bad_entry_jar = dir.path().join("bad_entry.jar");
        fs::write(&bad_entry_jar, &bad_hdr).unwrap();
        assert!(matches!(
            read_jar_entries(&bad_entry_jar, 25),
            Err(Error::Archive(_))
        ));

        // Non-UTF-8 entry name skipped gracefully
        let mut utf8_bytes = fs::read(&valid_jar).unwrap();
        replace_bytes_all(&mut utf8_bytes, b"CCCC", &[0xFF, 0xFE, 0xFD, 0xFC]);
        let non_utf8_jar = dir.path().join("non_utf8.jar");
        fs::write(&non_utf8_jar, &utf8_bytes).unwrap();
        let parsed = read_jar_entries(&non_utf8_jar, 25).unwrap();
        assert_eq!(parsed.classes.len(), 1);
    }

    #[test]
    fn test_multi_release_edge_cases_and_jar_services() {
        let dir = create_tempdir().unwrap();
        let cls = make_native_bytes("pkg/Demo");

        let mr_jar = dir.path().join("mr.jar");
        write_zip(
            &mr_jar,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    Some(b"Manifest-Version: 1.0\nMulti-Release: true\n"),
                ),
                ("META-INF/services/", None),
                ("META-INF/services/com.spi.Svc", Some(b"pkg.Impl\n")),
                ("META-INF/services/nested/bad", Some(b"pkg.Bad\n")),
                ("META-INF/versions/NoSlash.class", Some(&cls)),
                ("META-INF/versions/abc/pkg/Demo.class", Some(&cls)),
                ("META-INF/versions/8/pkg/Demo.class", Some(&cls)),
                ("META-INF/versions/25/pkg/Demo.class", Some(&cls)),
                ("META-INF/versions/21/pkg/Demo.class", Some(&cls)),
                ("META-INF/versions/11/pkg/Demo.class", Some(&cls)),
                ("META-INF/Other.class", Some(&cls)),
                ("pkg/Demo.class", Some(&cls)),
                ("DDDD", Some(b"raw")),
            ],
        );

        let contents = read_jar_entries(&mr_jar, 21).unwrap();
        assert_eq!(contents.classes.len(), 1);

        // read_jar_services edge cases: nonexistent, corrupt, corrupt local header, non-UTF-8, valid
        assert!(read_jar_services(&dir.path().join("missing.jar")).is_empty());
        let corrupt = dir.path().join("corrupt_svc.jar");
        fs::write(&corrupt, b"nope").unwrap();
        assert!(read_jar_services(&corrupt).is_empty());

        let mut bad_hdr = fs::read(&mr_jar).unwrap();
        if let Some(magic) = bad_hdr.get_mut(..4) {
            magic.copy_from_slice(b"XXXX");
        }
        let bad_svc_jar = dir.path().join("bad_svc.jar");
        fs::write(&bad_svc_jar, &bad_hdr).unwrap();
        assert_eq!(
            read_jar_services(&bad_svc_jar),
            BTreeSet::from(["com.spi.Svc".to_string()])
        );

        let mut non_utf8_bytes = fs::read(&mr_jar).unwrap();
        replace_bytes_all(&mut non_utf8_bytes, b"DDDD", &[0xFF, 0xFE, 0xFD, 0xFC]);
        let non_utf8_svc = dir.path().join("non_utf8_svc.jar");
        fs::write(&non_utf8_svc, &non_utf8_bytes).unwrap();
        let services = read_jar_services(&non_utf8_svc);
        assert_eq!(services, BTreeSet::from(["com.spi.Svc".to_string()]));
    }

    #[test]
    fn test_module_path_exploded_subdir_and_invalid_module_info_errors() {
        let dir = create_tempdir().unwrap();
        let cls = make_native_bytes("pkg/Demo");

        // Module path dir containing: exploded module subdir, plain subdir, plain file, automatic jar with service
        let mp = dir.path().join("mp");
        let exploded = mp.join("mod_exploded");
        fs::create_dir_all(exploded.join("pkg")).unwrap();
        fs::create_dir_all(mp.join("not_a_mod")).unwrap();
        fs::write(mp.join("ignore.txt"), "hi").unwrap();
        fs::write(
            exploded.join("module-info.class"),
            make_module_info_bytes("demo.exploded", &["com/spi/Svc"]),
        )
        .unwrap();
        fs::write(exploded.join("pkg/Demo.class"), &cls).unwrap();

        let provider_jar = mp.join("auto-prov-1.0.jar");
        write_zip(
            &provider_jar,
            &[
                ("META-INF/services/com.spi.Svc", Some(b"prov.Impl\n")),
                ("prov/Impl.class", Some(&make_native_bytes("prov/Impl"))),
            ],
        );

        let plain_file = dir.path().join("plain.txt");
        fs::write(&plain_file, "plain").unwrap();

        let sources = load_sources(
            &[],
            &[dir.path().join("nonexistent_mp"), plain_file, mp],
            &["demo.exploded".to_string()],
            25,
        )
        .unwrap();
        assert_eq!(sources.len(), 2);

        // Modular JAR with module-info.class lacking Module attribute -> InvalidModule
        let bad_mod_jar = dir.path().join("bad_mod.jar");
        write_zip(&bad_mod_jar, &[("module-info.class", Some(&cls))]);
        assert!(matches!(
            load_module_jar(&bad_mod_jar, 25),
            Err(Error::InvalidModule(_))
        ));

        // Exploded module dir with module-info.class lacking Module attribute -> InvalidModule
        let bad_exploded = dir.path().join("bad_exploded");
        fs::create_dir_all(&bad_exploded).unwrap();
        fs::write(bad_exploded.join("module-info.class"), &cls).unwrap();
        assert!(matches!(
            load_exploded_module(&bad_exploded),
            Err(Error::InvalidModule(_))
        ));
    }
}
