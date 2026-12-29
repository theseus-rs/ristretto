//! Filesystem, JAR, multi-release JAR, classpath, and JDK `JImage` loaders for the `jdeprscan`
//! CLI.

use crate::error::{Error, Result};
use crate::hierarchy::{ClassProvider, ClassSummary};
use crate::model::MultiReleaseMode;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassFile, JAVA_9};
use ristretto_jimage::Image;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// Search path entry in [`ClasspathProvider`].
enum ClasspathEntry {
    Directory(PathBuf),
    Jar {
        path: PathBuf,
        is_multi_release: bool,
        /// Maps JVM internal class name (`a/b/Foo`) to the ZIP entry name selected for `release`.
        index: HashMap<String, String>,
    },
}

/// System JDK `lib/modules` (`JImage`) lookup index.
struct JImageIndex {
    image: Image,
    /// Maps JVM internal package path (`java/util`, `javax/swing/table`) to module name.
    package_to_module: HashMap<String, String>,
    modules: Vec<String>,
}

impl JImageIndex {
    fn open(modules_path: &Path) -> Option<Self> {
        let image = Image::from_file(modules_path).ok()?;
        let module_names = image.module_names().ok()?;
        let mut package_to_module = HashMap::new();
        let mut modules = Vec::with_capacity(module_names.len());

        for mod_name in module_names {
            let resource_path = format!("/{mod_name}/module-info.class");
            if let Ok(res) = image.get_resource(&resource_path)
                && let Ok(cf) = ClassFile::from_slice(res.data())
            {
                let cp = &cf.constant_pool;
                for attr in &cf.attributes {
                    match attr {
                        Attribute::ModulePackages {
                            package_indexes, ..
                        } => {
                            for &pkg_idx in package_indexes {
                                if let Ok(pkg) = cp.try_get_package(pkg_idx) {
                                    package_to_module
                                        .insert(pkg.to_str_lossy().into_owned(), mod_name.clone());
                                }
                            }
                        }
                        Attribute::Module { module, .. } => {
                            for exp in &module.exports {
                                if let Ok(pkg) = cp.try_get_package(exp.index) {
                                    package_to_module
                                        .insert(pkg.to_str_lossy().into_owned(), mod_name.clone());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            modules.push(mod_name);
        }

        Some(Self {
            image,
            package_to_module,
            modules,
        })
    }

    fn load_bytes(&self, internal_name: &str) -> Option<Vec<u8>> {
        if let Some((pkg, _)) = internal_name.rsplit_once('/')
            && let Some(mod_name) = self.package_to_module.get(pkg)
        {
            let resource_path = format!("/{mod_name}/{internal_name}.class");
            if let Ok(res) = self.image.get_resource(&resource_path) {
                return Some(res.data().to_vec());
            }
        }

        // Fast fallback for `java.base` or unindexed packages.
        let base_path = format!("/java.base/{internal_name}.class");
        if let Ok(res) = self.image.get_resource(&base_path) {
            return Some(res.data().to_vec());
        }

        for mod_name in &self.modules {
            if mod_name == "java.base" {
                continue;
            }
            let resource_path = format!("/{mod_name}/{internal_name}.class");
            if let Ok(res) = self.image.get_resource(&resource_path) {
                return Some(res.data().to_vec());
            }
        }
        None
    }
}

/// Classpath + system JDK `JImage` class provider for `jdeprscan` CLI resolution.
pub(crate) struct ClasspathProvider {
    release: u16,
    entries: Vec<ClasspathEntry>,
    jimage: Option<JImageIndex>,
}

impl ClasspathProvider {
    /// Construct a provider from `--class-path` entries and auto-discovered host JDK `lib/modules`.
    pub(crate) fn new(class_path: &[PathBuf], release: u16) -> Self {
        let jimage = find_system_jdk_home()
            .map(|home| home.join("lib").join("modules"))
            .filter(|p| p.is_file())
            .and_then(|p| JImageIndex::open(&p));

        let mut provider = Self {
            release,
            entries: Vec::new(),
            jimage,
        };
        for path in class_path {
            provider.add_path(path);
        }
        provider
    }

    /// Add a directory or JAR file to the class search path (e.g., an explicit target directory or
    /// JAR being scanned).
    pub(crate) fn add_path(&mut self, path: &Path) {
        if path.is_dir() {
            self.entries
                .push(ClasspathEntry::Directory(path.to_path_buf()));
        } else if path.is_file()
            && let Some(entry) = index_jar_for_classpath(path, self.release)
        {
            self.entries.push(entry);
        }
    }

    /// Load raw `.class` bytes for `internal_name` (e.g., `com/example/App$Nested` or
    /// `java/lang/Thread$State`), searching `--class-path` entries first and then the host JDK
    /// `lib/modules` `JImage`.
    pub(crate) fn load_class_bytes(&self, internal_name: &str) -> Option<Vec<u8>> {
        let rel_class = format!("{internal_name}.class");
        for entry in &self.entries {
            match entry {
                ClasspathEntry::Directory(dir) => {
                    let candidate = dir.join(&rel_class);
                    if candidate.is_file()
                        && let Ok(bytes) = fs::read(&candidate)
                    {
                        return Some(bytes);
                    }
                }
                ClasspathEntry::Jar { path, index, .. } => {
                    if let Some(zip_entry_name) = index.get(internal_name)
                        && let Ok(file) = File::open(path)
                        && let Ok(mut zip) = ZipArchive::new(file)
                        && let Ok(mut zip_entry) = zip.by_name(zip_entry_name)
                    {
                        let mut bytes =
                            Vec::with_capacity(usize::try_from(zip_entry.size()).unwrap_or(0));
                        if zip_entry.read_to_end(&mut bytes).is_ok() {
                            return Some(bytes);
                        }
                    }
                }
            }
        }

        let img = self.jimage.as_ref()?;
        img.load_bytes(internal_name)
    }
}

impl ClassProvider for ClasspathProvider {
    fn load_class(&mut self, internal_name: &str) -> Option<ClassSummary> {
        let bytes = self.load_class_bytes(internal_name)?;
        ClassSummary::from_bytes(&bytes).ok()
    }

    fn has_system_jdk(&self) -> bool {
        self.jimage.is_some()
    }
}

/// Recursively load all `.class` files in `dir` (sorted deterministically by path), skipping
/// `module-info.class`.
pub(crate) fn load_directory_classes(dir: &Path) -> Result<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    collect_dir_class_paths(dir, &mut paths)?;
    paths.sort();

    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if path.file_name().and_then(|n| n.to_str()) == Some("module-info.class") {
            continue;
        }
        out.push(fs::read(&path)?);
    }
    Ok(out)
}

fn collect_dir_class_paths(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_dir_class_paths(&path, out)?;
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("class"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Load `.class` entries from a JAR archive according to `mode`.
pub(crate) fn load_jar_classes(path: &Path, mode: MultiReleaseMode) -> Result<Vec<Vec<u8>>> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)
        .map_err(|e| Error::Archive(format!("failed to read {}: {e}", path.display())))?;

    match mode {
        MultiReleaseMode::AllEntries => {
            let mut classes = Vec::new();
            for idx in 0..zip.len() {
                let mut entry = zip.by_index(idx).map_err(|e| {
                    Error::Archive(format!("failed to read entry in {}: {e}", path.display()))
                })?;
                if entry.is_dir() {
                    continue;
                }
                let Ok(name) = entry.name() else {
                    continue;
                };
                let name = name.into_owned();
                if !is_scannable_jar_class_entry(&name) {
                    continue;
                }
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                entry.read_to_end(&mut bytes)?;
                classes.push(bytes);
            }
            Ok(classes)
        }
        MultiReleaseMode::ReleaseOverlay(target_release) => {
            let is_mr = read_jar_is_multi_release(&mut zip);
            let mut selected: BTreeMap<String, (u16, Vec<u8>)> = BTreeMap::new();
            for idx in 0..zip.len() {
                let mut entry = zip.by_index(idx).map_err(|e| {
                    Error::Archive(format!("failed to read entry in {}: {e}", path.display()))
                })?;
                if entry.is_dir() {
                    continue;
                }
                let Ok(name) = entry.name() else {
                    continue;
                };
                let name = name.into_owned();
                if !is_scannable_jar_class_entry(&name) {
                    continue;
                }

                if let Some(version_rest) = name.strip_prefix("META-INF/versions/") {
                    if !is_mr {
                        continue;
                    }
                    let Some((ver_str, rel_class)) = version_rest.split_once('/') else {
                        continue;
                    };
                    let Ok(entry_ver) = ver_str.parse::<u16>() else {
                        continue;
                    };
                    if entry_ver < JAVA_9.java()
                        || entry_ver > target_release
                        || rel_class.is_empty()
                    {
                        continue;
                    }
                    let replace = selected
                        .get(rel_class)
                        .is_none_or(|(prev_ver, _)| entry_ver >= *prev_ver);
                    if replace {
                        let mut bytes =
                            Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                        entry.read_to_end(&mut bytes)?;
                        selected.insert(rel_class.to_string(), (entry_ver, bytes));
                    }
                } else if !name.starts_with("META-INF/") && !selected.contains_key(&name) {
                    let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                    entry.read_to_end(&mut bytes)?;
                    selected.insert(name, (0, bytes));
                }
            }
            Ok(selected.into_values().map(|(_, bytes)| bytes).collect())
        }
    }
}

fn is_scannable_jar_class_entry(name: &str) -> bool {
    let is_class = Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("class"));
    if !is_class {
        return false;
    }
    let file_name = name.rsplit('/').next().unwrap_or(name);
    file_name != "module-info.class"
}

fn read_jar_is_multi_release(zip: &mut ZipArchive<File>) -> bool {
    let mut bytes = Vec::new();
    zip.by_name(ristretto_jar::MANIFEST_ENTRY_NAME)
        .ok()
        .and_then(|mut entry| entry.read_to_end(&mut bytes).ok())
        .and_then(|_| ristretto_jar::Manifest::from_bytes(&bytes).ok())
        .is_some_and(|manifest| manifest.is_multi_release())
}

fn index_jar_for_classpath(path: &Path, release: u16) -> Option<ClasspathEntry> {
    let file = File::open(path).ok()?;
    let mut zip = ZipArchive::new(file).ok()?;
    let is_multi_release = read_jar_is_multi_release(&mut zip);

    let mut best: HashMap<String, (u16, String)> = HashMap::new();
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
        let name = name.into_owned();
        if !is_scannable_jar_class_entry(&name) {
            continue;
        }

        if let Some(version_rest) = name.strip_prefix("META-INF/versions/") {
            if !is_multi_release {
                continue;
            }
            let Some((ver_str, rel_class)) = version_rest.split_once('/') else {
                continue;
            };
            let Ok(entry_ver) = ver_str.parse::<u16>() else {
                continue;
            };
            if entry_ver < JAVA_9.java() || entry_ver > release {
                continue;
            }
            if let Some(internal) = rel_class.strip_suffix(".class") {
                let replace = best
                    .get(internal)
                    .is_none_or(|(prev_ver, _)| entry_ver >= *prev_ver);
                if replace {
                    best.insert(internal.to_string(), (entry_ver, name));
                }
            }
        } else if !name.starts_with("META-INF/")
            && let Some(internal) = name.strip_suffix(".class")
            && !best.contains_key(internal)
        {
            best.insert(internal.to_string(), (0, name));
        }
    }

    let index = best
        .into_iter()
        .map(|(internal, (_, entry_name))| (internal, entry_name))
        .collect();
    Some(ClasspathEntry::Jar {
        path: path.to_path_buf(),
        is_multi_release,
        index,
    })
}

/// Check if a file starts with the ZIP local file header magic (`PK\x03\x04` or `PK\x05\x06`).
pub(crate) fn is_zip_file(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && (magic == *b"PK\x03\x04" || magic == *b"PK\x05\x06")
}

/// Locate a host JDK home directory containing `lib/modules` (`RISTRETTO_JDK_25_HOME`,
/// `JAVA_HOME`, or `~/.ristretto/<platform>/<version>`).
pub(crate) fn find_system_jdk_home() -> Option<PathBuf> {
    if let Some(home) = env::var_os("RISTRETTO_JDK_25_HOME") {
        let path = PathBuf::from(home);
        if has_jimage(&path) {
            return Some(path);
        }
    }

    if let Some(java_home) = env::var_os("JAVA_HOME") {
        let path = PathBuf::from(java_home);
        if has_jimage(&path) {
            return Some(path);
        }
    }

    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let base = PathBuf::from(home).join(".ristretto");
    if !base.is_dir() {
        return None;
    }

    let mut candidates = Vec::new();
    for entry in fs::read_dir(&base).ok()?.flatten() {
        let platform_path = entry.path();
        if !platform_path.is_dir() {
            continue;
        }
        for preferred in ["25", "21", "17", "11"] {
            let jdk = platform_path.join(preferred);
            if has_jimage(&jdk) {
                return Some(jdk);
            }
        }
        if let Ok(sub) = fs::read_dir(&platform_path) {
            for child in sub.flatten() {
                let p = child.path();
                if has_jimage(&p) {
                    candidates.push(p);
                }
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

fn has_jimage(path: &Path) -> bool {
    path.join("lib").join("modules").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        Exports, ExportsFlags, ModuleAccessFlags, ModuleAttribute,
    };
    use ristretto_classfile::{ClassAccessFlags, ConstantPool, JAVA_21};
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn make_class_bytes(internal_name: &str) -> Vec<u8> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class(internal_name).unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut out = Vec::new();
        cf.to_bytes(&mut out).unwrap();
        out
    }

    #[test]
    fn test_jimage_index_open_and_load_fallbacks() {
        // Build a synthetic java.base module-info.class with valid + invalid package indexes
        // in BOTH Attribute::ModulePackages and Attribute::Module::exports.
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("module-info").unwrap();
        let mod_name_idx = cp.add_module("java.base").unwrap();
        let pkg_idx_1 = cp.add_package("java/lang").unwrap();
        let pkg_idx_2 = cp.add_package("java/util").unwrap();
        let pkg_attr = cp.add_utf8("ModulePackages").unwrap();
        let mod_attr = cp.add_utf8("Module").unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::MODULE,
            this_class: this_cls,
            super_class: 0,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: vec![
                Attribute::ModulePackages {
                    name_index: pkg_attr,
                    package_indexes: vec![pkg_idx_1, 999],
                },
                Attribute::Module {
                    name_index: mod_attr,
                    module: Box::new(ModuleAttribute {
                        module_name_index: mod_name_idx,
                        flags: ModuleAccessFlags::empty(),
                        version_index: 0,
                        requires: Vec::new(),
                        exports: vec![
                            Exports {
                                index: pkg_idx_2,
                                flags: ExportsFlags::empty(),
                                to_index: Vec::new(),
                            },
                            Exports {
                                index: 999,
                                flags: ExportsFlags::empty(),
                                to_index: Vec::new(),
                            },
                        ],
                        opens: Vec::new(),
                        uses: Vec::new(),
                        provides: Vec::new(),
                    }),
                },
            ],
            code_source_url: None,
        };
        let mut mod_info_bytes = Vec::new();
        cf.to_bytes(&mut mod_info_bytes).unwrap();

        let indexed_cls = make_class_bytes("java/lang/Indexed");
        let base_fallback_cls = make_class_bytes("unindexed/BaseOnly");
        let other_mod_cls = make_class_bytes("other/CustomCls");

        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();
        let jimage_path = dir.path().join("modules");
        let mut writer = ristretto_jimage::ImageWriter::new();
        writer
            .add_resource("/java.base/module-info.class", mod_info_bytes)
            .unwrap();
        writer
            .add_resource("/java.base/java/lang/Indexed.class", indexed_cls.clone())
            .unwrap();
        writer
            .add_resource(
                "/java.base/unindexed/BaseOnly.class",
                base_fallback_cls.clone(),
            )
            .unwrap();
        // Invalid module-info.class exercises the parse-failure path in JImageIndex::open
        writer
            .add_resource("/custom.mod/module-info.class", b"corrupt".to_vec())
            .unwrap();
        writer
            .add_resource("/custom.mod/other/CustomCls.class", other_mod_cls.clone())
            .unwrap();
        writer.write_to_file(&jimage_path).unwrap();

        let index = JImageIndex::open(&jimage_path).unwrap();
        assert_eq!(index.load_bytes("java/lang/Indexed"), Some(indexed_cls));
        // Indexed package but missing class falls through to fallback loops
        assert!(index.load_bytes("java/lang/Missing").is_none());
        // Unindexed package in java.base hits java.base fast fallback
        assert_eq!(
            index.load_bytes("unindexed/BaseOnly"),
            Some(base_fallback_cls)
        );
        // Unindexed package in non-java.base module hits module loop fallback
        assert_eq!(index.load_bytes("other/CustomCls"), Some(other_mod_cls));
        assert!(index.load_bytes("does/not/Exist").is_none());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises AllEntries, ReleaseOverlay, and classpath indexing across multi-release and non-MR JAR edge cases"
    )]
    fn test_jar_loaders_release_overlay_and_classpath_indexing() {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();
        let c_base = make_class_bytes("p/App");
        let c_v11 = make_class_bytes("p/AppV11");
        let c_v17 = make_class_bytes("p/AppV17");
        let c_v21 = make_class_bytes("p/AppV21");
        let c_only_base = make_class_bytes("p/BaseOnly");

        // Multi-release JAR exercising every branch of ReleaseOverlay and index_jar_for_classpath
        let mr_jar = dir.path().join("mr.jar");
        {
            let file = File::create(&mr_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.add_directory("p/", opts).unwrap();
            zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
            zip.write_all(b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n")
                .unwrap();
            zip.start_file("module-info.class", opts).unwrap();
            zip.write_all(b"skip").unwrap();
            zip.start_file("META-INF/extra.class", opts).unwrap();
            zip.write_all(&c_base).unwrap();
            // Malformed version paths under META-INF/versions/
            zip.start_file("META-INF/versions/orphan.class", opts)
                .unwrap();
            zip.write_all(&c_base).unwrap();
            zip.start_file("META-INF/versions/notanum/p/A.class", opts)
                .unwrap();
            zip.write_all(&c_base).unwrap();
            zip.start_file("META-INF/versions/8/p/TooOld.class", opts)
                .unwrap();
            zip.write_all(&c_base).unwrap();
            zip.start_file("META-INF/versions/21/p/App.class", opts)
                .unwrap();
            zip.write_all(&c_v21).unwrap();
            // Version 17 BEFORE version 11 AND BEFORE base -> covers replace=true, replace=false, and base already present
            zip.start_file("META-INF/versions/17/p/App.class", opts)
                .unwrap();
            zip.write_all(&c_v17).unwrap();
            zip.start_file("META-INF/versions/11/p/App.class", opts)
                .unwrap();
            zip.write_all(&c_v11).unwrap();
            zip.start_file("META-INF/versions/17/p/UPPER.CLASS", opts)
                .unwrap();
            zip.write_all(&c_v17).unwrap();
            zip.start_file("p/App.class", opts).unwrap();
            zip.write_all(&c_base).unwrap();
            zip.start_file("p/BaseOnly.class", opts).unwrap();
            zip.write_all(&c_only_base).unwrap();
            zip.finish().unwrap();
        }

        // AllEntries scans every non-module-info .class entry
        let all = load_jar_classes(&mr_jar, MultiReleaseMode::AllEntries).unwrap();
        assert!(all.len() >= 9);

        // ReleaseOverlay(17) picks v17 for p/App and base for p/BaseOnly
        let overlay = load_jar_classes(&mr_jar, MultiReleaseMode::ReleaseOverlay(17)).unwrap();
        assert!(overlay.contains(&c_v17));
        assert!(overlay.contains(&c_only_base));
        assert!(!overlay.contains(&c_v11));
        assert!(!overlay.contains(&c_v21));

        // index_jar_for_classpath & ClasspathProvider on MR JAR + deleted JAR fallback
        let mut provider = ClasspathProvider::new(&[], 17);
        provider.add_path(&mr_jar);
        assert_eq!(provider.load_class_bytes("p/App"), Some(c_v17));
        assert_eq!(
            provider.load_class_bytes("p/BaseOnly"),
            Some(c_only_base.clone())
        );

        // Corrupting the stored entry's CRC triggers read_to_end failure in load_class_bytes
        let crc_jar = dir.path().join("bad_crc.jar");
        {
            let file = File::create(&crc_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zip.start_file("p/BadCrc.class", opts).unwrap();
            zip.write_all(&c_only_base).unwrap();
            zip.finish().unwrap();
        }
        let mut crc_provider = ClasspathProvider::new(&[], 17);
        crc_provider.add_path(&crc_jar);
        let mut crc_raw = fs::read(&crc_jar).unwrap();
        // Flip a byte in the stored class payload (`0xCAFEBABE`) so `by_name` succeeds and
        // `read_to_end` fails CRC-32 verification against the central directory.
        let payload_pos = crc_raw
            .windows(4)
            .position(|w| w == [0xCA, 0xFE, 0xBA, 0xBE])
            .unwrap();
        if let Some(payload_byte) = crc_raw.get_mut(payload_pos) {
            *payload_byte ^= 0xFF;
        }
        fs::write(&crc_jar, &crc_raw).unwrap();
        assert!(crc_provider.load_class_bytes("p/BadCrc").is_none());

        // Removing the JAR after indexing exercises the failed reopen/read path
        fs::remove_file(&mr_jar).unwrap();
        assert!(provider.load_class_bytes("p/App").is_none());

        // Non-multi-release JAR containing META-INF/versions/17/p/App.class ignores versioned entry
        let plain_jar = dir.path().join("plain.jar");
        {
            let file = File::create(&plain_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("META-INF/versions/17/p/App.class", opts)
                .unwrap();
            zip.write_all(&c_v11).unwrap();
            zip.start_file("p/BaseOnly.class", opts).unwrap();
            zip.write_all(&c_only_base).unwrap();
            zip.finish().unwrap();
        }
        let plain_overlay =
            load_jar_classes(&plain_jar, MultiReleaseMode::ReleaseOverlay(17)).unwrap();
        assert_eq!(plain_overlay, vec![c_only_base.clone()]);
        let plain_entry = index_jar_for_classpath(&plain_jar, 17).unwrap();
        assert!(matches!(
            plain_entry,
            ClasspathEntry::Jar {
                is_multi_release: false,
                ..
            }
        ));

        // Corrupt local file header with intact central directory -> by_index Err in all JAR readers
        let corrupt_jar = dir.path().join("corrupt_lfh.jar");
        let mut raw = fs::read(&plain_jar).unwrap();
        if let Some(sig) = raw.get_mut(0..4) {
            sig.copy_from_slice(b"XXXX");
        }
        fs::write(&corrupt_jar, &raw).unwrap();
        assert!(load_jar_classes(&corrupt_jar, MultiReleaseMode::AllEntries).is_err());
        assert!(load_jar_classes(&corrupt_jar, MultiReleaseMode::ReleaseOverlay(17)).is_err());
        assert!(index_jar_for_classpath(&corrupt_jar, 17).is_some());

        // Directory loader skips module-info.class and non-.class files
        let cls_dir = dir.path().join("cls_dir");
        fs::create_dir_all(cls_dir.join("p")).unwrap();
        fs::write(cls_dir.join("module-info.class"), b"skip").unwrap();
        fs::write(cls_dir.join("README.txt"), b"skip").unwrap();
        fs::write(cls_dir.join("p/BaseOnly.class"), &c_only_base).unwrap();
        let dir_classes = load_directory_classes(&cls_dir).unwrap();
        assert_eq!(dir_classes, vec![c_only_base]);

        // is_zip_file on missing file, plain text, and empty ZIP signature
        assert!(!is_zip_file(&dir.path().join("nope.jar")));
        assert!(!is_zip_file(&cls_dir.join("README.txt")));
        let empty_zip = dir.path().join("empty.zip");
        fs::write(&empty_zip, b"PK\x05\x06").unwrap();
        assert!(is_zip_file(&empty_zip));
    }
}
