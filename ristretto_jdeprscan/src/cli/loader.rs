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
