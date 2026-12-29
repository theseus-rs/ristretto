use super::class_reader::{BinaryClassInfo, BinaryModuleInfo, parse_class_symbol};
use crate::error::{Error, Result};
use crate::intern::Symbol;
use crate::options::CompilerOptions;
use crate::sema::env::ClassSymbol;
use crate::version::SourceVersion;
use ahash::{AHashMap, AHashSet, RandomState};
use dashmap::DashMap;
use parking_lot::{Mutex, Once};
use ristretto_jimage::Image;
use std::collections::BTreeSet;
use std::fmt::{self, Debug, Formatter};
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use zip::ZipArchive;

/// Cap initial ZIP entry buffer preallocation so a forged central-directory size cannot OOM.
const MAX_ZIP_ENTRY_PREALLOC: usize = 1024 * 1024;

/// Outcome of loading a class from boot/JDK sources so corrupt or unsupported-version `.class`
/// files do not fall through to unpatched JDK images or user `-cp` entries.
enum LoadOutcome<T> {
    Loaded(T),
    Invalid,
    NotFound,
}

/// Shared lazily-indexed `JImage` state (`$JAVA_HOME/lib/modules`, Java 9+).
type PackageModulesEntry = Option<Arc<[(String, bool)]>>;

struct JImageState {
    image: Arc<Image>,
    has_packages_tree: bool,
    full_index: Once,
    indexed: AtomicBool,
    classes: parking_lot::RwLock<AHashMap<String, String>>,
    packages: parking_lot::RwLock<AHashMap<String, Vec<String>>>,
    package_prefixes: parking_lot::RwLock<AHashSet<String>>,
    modules: parking_lot::RwLock<AHashMap<String, Arc<BinaryModuleInfo>>>,
    /// Cached `/packages/<dotted>` module lists keyed by slash-separated internal package name.
    package_modules_cache: DashMap<String, PackageModulesEntry, RandomState>,
}

impl JImageState {
    fn new(image: Image) -> Self {
        let has_packages_tree = image.has_resource("/packages");
        Self {
            image: Arc::new(image),
            has_packages_tree,
            full_index: Once::new(),
            indexed: AtomicBool::new(false),
            classes: parking_lot::RwLock::new(AHashMap::new()),
            packages: parking_lot::RwLock::new(AHashMap::new()),
            package_prefixes: parking_lot::RwLock::new(AHashSet::new()),
            modules: parking_lot::RwLock::new(AHashMap::new()),
            package_modules_cache: DashMap::with_hasher(RandomState::new()),
        }
    }

    fn lookup_package_modules(&self, pkg_internal: &str) -> Option<Arc<[(String, bool)]>> {
        if let Some(entry) = self.package_modules_cache.get(pkg_internal) {
            return entry.value().clone();
        }
        let dotted = pkg_internal.replace('/', ".");
        let loaded: Option<Arc<[(String, bool)]>> = self
            .image
            .find_package_modules(&dotted)
            .ok()
            .flatten()
            .map(Arc::from);
        self.package_modules_cache
            .insert(pkg_internal.to_string(), loaded.clone());
        loaded
    }

    fn ensure_indexed(&self) {
        self.full_index.call_once(|| {
            let Ok(entries) = self.image.list_entries() else {
                return;
            };
            let mut classes = AHashMap::with_capacity(entries.len());
            let mut packages: AHashMap<String, Vec<String>> = AHashMap::with_capacity(2048);
            let mut package_prefixes: AHashSet<String> = AHashSet::with_capacity(2560);
            for entry in entries {
                let full = entry.full_name();
                let Some(without_ext) = full.strip_suffix(".class") else {
                    continue;
                };
                let Some(after_slash) = without_ext.strip_prefix('/') else {
                    continue;
                };
                let Some((_module, internal)) = after_slash.split_once('/') else {
                    continue;
                };
                if internal == "module-info" {
                    continue;
                }
                let internal_owned = internal.to_string();
                let pkg = internal_owned
                    .rsplit_once('/')
                    .map_or("", |(p, _)| p)
                    .to_string();
                insert_package_prefixes(&mut package_prefixes, &pkg);
                if internal.ends_with("/package-info") {
                    continue;
                }
                packages
                    .entry(pkg)
                    .or_default()
                    .push(internal_owned.clone());
                classes
                    .entry(internal_owned)
                    .or_insert_with(|| full.to_string());
            }
            *self.classes.write() = classes;
            *self.packages.write() = packages;
            *self.package_prefixes.write() = package_prefixes;
            self.indexed.store(true, Ordering::Release);
        });
    }
}

type ModuleExportsMap = AHashMap<String, Vec<String>>;

/// Owning module lookup result for a binary class on the classpath or JDK.
pub(crate) enum ClassModule {
    /// Class does not exist on the classpath or JDK.
    NotFound,
    /// Class exists in an unnamed module (user classpath or Java 8 bootclasspath).
    Unnamed,
    /// Class belongs to a named JPMS module.
    Named(String),
}

/// Thread-safe, lazily indexed binary class and module symbol provider.
///
/// Designed for zero-overhead startup on small compilations (`HelloWorld.java` hits `java.base`
/// directly in `lib/modules` without scanning 30,000 entries) and lock-free parallel lookups across
/// 1,800+ files on large compilations.
pub struct ClassPathIndex {
    observable: Option<AHashSet<String>>,
    /// Module-path roots and dependencies resolved for the unnamed module.
    resolved_modules: AHashSet<String>,
    default_modules: std::sync::OnceLock<AHashSet<String>>,
    exports: Vec<crate::options::AddExport>,
    /// Optional `JImage` (`$JAVA_HOME/lib/modules`, Java 9+).
    jimage: Option<Arc<JImageState>>,
    /// Optional `ct.sym` provider when `--release N` is configured.
    ct_sym: Option<Arc<CtSymProvider>>,
    /// Boot / JDK archive entries (`-bootclasspath` or Java 8 `rt.jar` / `ext/*.jar`).
    boot_entries: Arc<[ClassPathSource]>,
    pub(crate) patch_roots: Vec<(PathBuf, String)>,
    /// Modules discovered on `--module-path` (`Some(info)` for explicit modules, `None` for automatic JARs).
    module_path_modules: AHashMap<String, Option<Arc<BinaryModuleInfo>>>,
    duplicate_module: Option<String>,
    /// Ordered class path after wildcard and manifest expansion, excluding the module path.
    pub(crate) source_roots: Vec<PathBuf>,
    /// Ordered user classpath / default `.` / module-path entries (searched AFTER JDK/boot classes).
    user_entries: Vec<ClassPathSource>,
    /// Shared lock-free cache for immutable JDK/boot classes (positive hits only).
    boot_cache: Arc<DashMap<String, Arc<BinaryClassInfo>>>,
    /// Per-compilation lock-free cache for user classpath classes (never shared across compiles).
    user_cache: DashMap<String, Arc<BinaryClassInfo>>,
    /// Shared lock-free cache for directly parsed immutable JDK/boot [`ClassSymbol`]s.
    boot_symbol_cache: Arc<DashMap<Symbol, Arc<ClassSymbol>, RandomState>>,
    /// Per-compilation lock-free cache for user classpath [`ClassSymbol`]s.
    user_symbol_cache: DashMap<Symbol, Arc<ClassSymbol>, RandomState>,
    /// Lazily cached module export index (`module_name -> Option<package -> qualified_targets>`).
    module_exports_cache: DashMap<String, Option<Arc<ModuleExportsMap>>>,
    /// Detected or configured `JAVA_HOME`.
    java_home: Option<PathBuf>,
    /// `--release` version used to construct this index (`None` if host JDK image is used).
    release: Option<SourceVersion>,
    /// Whether `--system none` was configured when constructing this index.
    no_system: bool,
    /// Whether explicit `-bootclasspath` entries were used to construct this index.
    has_boot_class_path: bool,
}

impl Debug for ClassPathIndex {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClassPathIndex")
            .field("java_home", &self.java_home)
            .field("has_jimage", &self.jimage.is_some())
            .field("has_ct_sym", &self.ct_sym.is_some())
            .field("boot_entries", &self.boot_entries.len())
            .field("user_entries", &self.user_entries.len())
            .field(
                "cached_classes",
                &(self.boot_cache.len()
                    + self.user_cache.len()
                    + self.boot_symbol_cache.len()
                    + self.user_symbol_cache.len()),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum ClassPathSource {
    Directory(Arc<DirectoryClassProvider>),
    Jar(Arc<ZipClassProvider>),
    Jmod(Arc<ZipClassProvider>),
}

impl ClassPathSource {
    fn module_name(&self) -> Option<&str> {
        match self {
            Self::Directory(dir) => dir.module_name.as_deref(),
            Self::Jar(jar) | Self::Jmod(jar) => jar.module_name.as_deref(),
        }
    }

    fn has_class(&self, name: &str) -> bool {
        match self {
            Self::Directory(dir) => dir.has_class(name),
            Self::Jar(jar) | Self::Jmod(jar) => jar.entries.contains_key(name),
        }
    }
}

/// Immediate directory listing for a single classpath directory level.
struct DirListing {
    /// Immediate subdirectory names (potential package segments).
    subdirs: AHashSet<String>,
    /// Immediate `.class` file stems (without `.class`).
    classes: AHashSet<String>,
}

/// Lazily-cached classpath directory provider.
///
/// Cache positive and negative listings until the compiler writes class files.
struct DirectoryClassProvider {
    module_name: Option<String>,
    root: PathBuf,
    is_default_cwd: bool,
    root_listing: parking_lot::RwLock<std::sync::OnceLock<Option<Arc<DirListing>>>>,
    nested_listings: DashMap<String, Option<Arc<DirListing>>>,
    all_classes: parking_lot::RwLock<std::sync::OnceLock<Arc<[String]>>>,
}

impl DirectoryClassProvider {
    fn new(root: PathBuf) -> Self {
        Self {
            module_name: None,
            root,
            is_default_cwd: false,
            root_listing: parking_lot::RwLock::default(),
            nested_listings: DashMap::new(),
            all_classes: parking_lot::RwLock::default(),
        }
    }

    fn new_default_cwd(root: PathBuf) -> Self {
        Self {
            is_default_cwd: true,
            ..Self::new(root)
        }
    }

    fn all_classes(&self) -> Arc<[String]> {
        self.all_classes
            .read()
            .get_or_init(|| {
                let max_dirs = if self.is_default_cwd { 1_024 } else { 8_192 };
                Arc::from(collect_dir_classes(&self.root, max_dirs))
            })
            .clone()
    }

    fn scan_dir(path: &Path) -> Option<DirListing> {
        let rd = std::fs::read_dir(path).ok()?;
        let mut subdirs = AHashSet::new();
        let mut classes = AHashSet::new();
        for entry in rd.flatten() {
            let Ok(file_name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let is_dir = if ft.is_symlink() {
                entry.path().is_dir()
            } else {
                ft.is_dir()
            };
            if is_dir {
                subdirs.insert(file_name);
            } else if let Some(stem) = file_name.strip_suffix(".class") {
                let is_readable_file = if ft.is_symlink() {
                    entry.path().is_file()
                } else {
                    !ft.is_dir()
                };
                if is_readable_file {
                    classes.insert(stem.to_string());
                }
            }
        }
        Some(DirListing { subdirs, classes })
    }

    fn root_listing(&self) -> Option<Arc<DirListing>> {
        self.root_listing
            .read()
            .get_or_init(|| Self::scan_dir(&self.root).map(Arc::new))
            .clone()
    }

    fn nested_listing(&self, rel_dir: &str) -> Option<Arc<DirListing>> {
        let root = self.root_listing()?;
        if let Some(cached) = self.nested_listings.get(rel_dir) {
            return cached.clone();
        }
        // Verify the top-level segment exists before touching any nested path or allocating.
        let first = rel_dir.split('/').next().unwrap_or(rel_dir);
        if !root.subdirs.contains(first) {
            return None;
        }
        // Walk segments top-down so nonexistent intermediate packages short-circuit without I/O.
        let mut cur_path = String::with_capacity(rel_dir.len());
        let mut cur_listing: Option<Arc<DirListing>> = None;
        for (idx, seg) in rel_dir.split('/').enumerate() {
            if idx > 0 {
                if !cur_listing
                    .as_ref()
                    .is_some_and(|l| l.subdirs.contains(seg))
                {
                    return None;
                }
                cur_path.push('/');
            }
            cur_path.push_str(seg);
            if let Some(cached) = self.nested_listings.get(cur_path.as_str()) {
                cur_listing.clone_from(&cached);
            } else {
                let scanned = Self::scan_dir(&self.root.join(&cur_path)).map(Arc::new);
                self.nested_listings
                    .insert(cur_path.clone(), scanned.clone());
                cur_listing = scanned;
            }
            cur_listing.as_ref()?;
        }
        cur_listing
    }

    fn has_class(&self, internal_name: &str) -> bool {
        if let Some((pkg, cls)) = internal_name.rsplit_once('/') {
            self.nested_listing(pkg)
                .is_some_and(|listing| listing.classes.contains(cls))
        } else {
            self.root_listing()
                .is_some_and(|listing| listing.classes.contains(internal_name))
        }
    }

    fn load_with<T>(
        &self,
        internal_name: &str,
        parse: fn(&[u8], Option<String>) -> Option<T>,
    ) -> Option<T> {
        let path = self.root.join(format!("{internal_name}.class"));
        let bytes = std::fs::read(&path).ok()?;
        parse(&bytes, self.module_name.clone())
    }

    fn has_dir(&self, rel_dir: &str) -> bool {
        if rel_dir.is_empty() {
            return self.root_listing().is_some();
        }
        let Some(root) = self.root_listing() else {
            return false;
        };
        if let Some((parent, leaf)) = rel_dir.rsplit_once('/') {
            self.nested_listing(parent)
                .is_some_and(|listing| listing.subdirs.contains(leaf))
        } else {
            root.subdirs.contains(rel_dir)
        }
    }

    fn collect_package_classes(&self, package_internal: &str, results: &mut BTreeSet<String>) {
        if package_internal.is_empty() {
            if let Some(listing) = self.root_listing() {
                results.extend(listing.classes.iter().cloned());
            }
        } else if let Some(listing) = self.nested_listing(package_internal) {
            for stem in &listing.classes {
                results.insert(format!("{package_internal}/{stem}"));
            }
        }
    }
}

struct ZipClassProvider {
    /// Underlying ZIP archive protected by a mutex for random-access decompression.
    archive: Mutex<ZipArchive<ZipBacking>>,
    /// `internal_name -> zip entry index`.
    entries: AHashMap<String, usize>,
    /// `internal_pkg -> list of internal class names`.
    packages: AHashMap<String, Vec<String>>,
    /// All package internal names and their `/` prefixes (`"org"`, `"org/w3c"`, ...).
    package_prefixes: AHashSet<String>,
    /// Module name if JMOD or modular JAR.
    module_name: Option<String>,
    /// Manifest override, used only when this JAR is on the module path.
    automatic_module_name: Option<String>,
    manifest_class_path: String,
}

enum ZipBacking {
    File(BufReader<File>),
    Bytes(Cursor<Vec<u8>>),
}

impl Read for ZipBacking {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Bytes(c) => c.read(buf),
        }
    }
}

impl std::io::Seek for ZipBacking {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(f) => f.seek(pos),
            Self::Bytes(c) => c.seek(pos),
        }
    }
}

impl ZipClassProvider {
    fn open_jar(path: &Path, target: u16) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error::io(Some(path.to_path_buf()), e))?;
        Ok(Self::from_archive(
            ZipArchive::new(ZipBacking::File(BufReader::with_capacity(64 * 1024, file)))?,
            "",
            None,
            target,
        ))
    }

    fn open_jmod(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| Error::io(Some(path.to_path_buf()), e))?;
        let zip_bytes = if bytes.starts_with(b"JM") && bytes.len() >= 4 {
            bytes.get(4..).unwrap_or(&[]).to_vec()
        } else {
            bytes
        };
        let mod_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string);
        Ok(Self::from_archive(
            ZipArchive::new(ZipBacking::Bytes(Cursor::new(zip_bytes)))?,
            "classes/",
            mod_name,
            0,
        ))
    }

    fn from_archive(
        mut archive: ZipArchive<ZipBacking>,
        prefix: &str,
        module_name: Option<String>,
        target: u16,
    ) -> Self {
        let (target, automatic_module_name, manifest_class_path) =
            ClassPathIndex::archive_manifest(&mut archive, target);
        let mut versions = AHashMap::new();
        let len = archive.len();
        let mut entries = AHashMap::with_capacity(len);
        let mut packages: AHashMap<String, Vec<String>> = AHashMap::new();
        let mut package_prefixes: AHashSet<String> = AHashSet::new();
        for idx in 0..len {
            let Some(Ok(raw_name)) = archive.name_for_index(idx) else {
                continue;
            };
            let Some(stripped) = raw_name.strip_prefix(prefix) else {
                continue;
            };
            let Some(internal) = stripped.strip_suffix(".class") else {
                continue;
            };
            let Some((version, internal)) = ClassPathIndex::versioned_entry(internal, target)
            else {
                continue;
            };
            if versions.get(internal).is_some_and(|&v| v >= version) {
                continue;
            }
            if version > 0 {
                versions.insert(internal.to_owned(), version);
            }
            if let Some(previous) = entries.get_mut(internal) {
                *previous = idx;
                continue;
            }
            let internal_owned = internal.to_string();
            let pkg = internal_owned
                .rsplit_once('/')
                .map_or("", |(p, _)| p)
                .to_string();
            insert_package_prefixes(&mut package_prefixes, &pkg);
            packages
                .entry(pkg)
                .or_default()
                .push(internal_owned.clone());
            entries.insert(internal_owned, idx);
        }
        Self {
            archive: Mutex::new(archive),
            entries,
            packages,
            package_prefixes,
            module_name,
            automatic_module_name,
            manifest_class_path,
        }
    }

    fn load_with<T>(
        &self,
        internal_name: &str,
        parse: fn(&[u8], Option<String>) -> Option<T>,
    ) -> Option<T> {
        let &idx = self.entries.get(internal_name)?;
        let buf = {
            let mut guard = self.archive.lock();
            let mut entry = guard.by_index(idx).ok()?;
            let cap = usize::try_from(entry.size())
                .unwrap_or(2048)
                .min(MAX_ZIP_ENTRY_PREALLOC);
            let mut buf = Vec::with_capacity(cap);
            entry.read_to_end(&mut buf).ok()?;
            buf
        };
        parse(&buf, self.module_name.clone())
    }
}

/// Pure-Rust `lib/ct.sym` historical API symbol provider for `--release 8..25`.
struct CtSymProvider {
    archive: Mutex<ZipArchive<BufReader<File>>>,
    /// `internal_name -> (module_name, zip entry index)`.
    entries: AHashMap<String, (String, usize)>,
    /// `internal_pkg -> list of internal class names`.
    packages: AHashMap<String, Vec<String>>,
    /// All package internal names and their `/` prefixes.
    package_prefixes: AHashSet<String>,
    /// `module_name -> zip entry index of module-info.sig`.
    modules: AHashMap<String, usize>,
    /// Lock-free cache of parsed `module-info.sig` descriptors (avoids re-inflating under `archive` lock).
    module_cache: DashMap<String, Option<Arc<BinaryModuleInfo>>>,
}

impl CtSymProvider {
    fn open(path: &Path, release: SourceVersion) -> Result<Option<Self>> {
        let Some(code) = release.ct_sym_code() else {
            return Ok(None);
        };
        if !path.is_file() {
            return Ok(None);
        }
        let file = File::open(path).map_err(|e| Error::io(Some(path.to_path_buf()), e))?;
        let archive = ZipArchive::new(BufReader::with_capacity(64 * 1024, file))?;
        let len = archive.len();
        let mut entries = AHashMap::with_capacity(len / 2);
        let mut packages: AHashMap<String, Vec<String>> = AHashMap::new();
        let mut package_prefixes: AHashSet<String> = AHashSet::new();
        let mut modules = AHashMap::new();

        for idx in 0..len {
            let Some(Ok(raw_name)) = archive.name_for_index(idx) else {
                continue;
            };
            let Some(without_ext) = raw_name.strip_suffix(".sig") else {
                continue;
            };
            let Some((ver_codes, rest)) = without_ext.split_once('/') else {
                continue;
            };
            if !ver_codes.contains(code) {
                continue;
            }
            // In ct.sym (JDK 9+), layout is `<ver_codes>/<module>/<pkg>/<Class>.sig`
            // (for Java 8 inside JDK 25 ct.sym it is `8/<module>/<pkg>/<Class>.sig` or `8/<pkg>/<Class>.sig`).
            let (mod_name, internal) = if let Some((first, tail)) = rest.split_once('/') {
                if first.contains('.') || first == "java.base" || tail == "module-info" {
                    (first.to_string(), tail.to_string())
                } else {
                    ("java.base".to_string(), rest.to_string())
                }
            } else {
                ("java.base".to_string(), rest.to_string())
            };

            if internal == "module-info" {
                modules.insert(mod_name, idx);
                continue;
            }
            let pkg = internal.rsplit_once('/').map_or("", |(p, _)| p).to_string();
            insert_package_prefixes(&mut package_prefixes, &pkg);
            packages.entry(pkg).or_default().push(internal.clone());
            entries.insert(internal, (mod_name, idx));
        }

        if entries.is_empty() {
            return Ok(None);
        }

        Ok(Some(Self {
            archive: Mutex::new(archive),
            entries,
            packages,
            package_prefixes,
            modules,
            module_cache: DashMap::new(),
        }))
    }

    fn load_outcome<T>(
        &self,
        internal_name: &str,
        parse: fn(&[u8], Option<String>) -> Option<T>,
    ) -> LoadOutcome<T> {
        let Some((mod_name, idx)) = self.entries.get(internal_name) else {
            return LoadOutcome::NotFound;
        };
        let buf = {
            let mut guard = self.archive.lock();
            let Ok(mut entry) = guard.by_index(*idx) else {
                return LoadOutcome::Invalid;
            };
            let cap = usize::try_from(entry.size())
                .unwrap_or(1024)
                .min(MAX_ZIP_ENTRY_PREALLOC);
            let mut buf = Vec::with_capacity(cap);
            if entry.read_to_end(&mut buf).is_err() {
                return LoadOutcome::Invalid;
            }
            buf
        };
        match parse(&buf, Some(mod_name.clone())) {
            Some(val) => LoadOutcome::Loaded(val),
            None => LoadOutcome::Invalid,
        }
    }

    fn load_module(&self, module_name: &str) -> Option<Arc<BinaryModuleInfo>> {
        if let Some(cached) = self.module_cache.get(module_name) {
            return cached.clone();
        }
        let parsed = self.modules.get(module_name).and_then(|&idx| {
            let buf = {
                let mut guard = self.archive.lock();
                let mut entry = guard.by_index(idx).ok()?;
                let cap = usize::try_from(entry.size())
                    .unwrap_or(1024)
                    .min(MAX_ZIP_ENTRY_PREALLOC);
                let mut buf = Vec::with_capacity(cap);
                entry.read_to_end(&mut buf).ok()?;
                buf
            };
            BinaryClassInfo::parse(&buf, Some(module_name.to_string()))?
                .module
                .map(Arc::new)
        });
        self.module_cache
            .insert(module_name.to_string(), parsed.clone());
        parsed
    }
}

impl ClassPathIndex {
    /// Construct a [`ClassPathIndex`] from [`CompilerOptions`], opening `lib/modules` or `rt.jar`,
    /// optional `lib/ct.sym`, and all user classpath/module-path entries.
    ///
    /// # Errors
    ///
    /// Returns an error if an explicit JDK image or archive cannot be opened.
    pub fn from_options(options: &CompilerOptions) -> Result<Self> {
        options.validate_release_platform(None)?;
        let java_home = if options.no_system {
            None
        } else {
            options
                .java_home
                .clone()
                .or_else(discover_default_java_home)
        };

        let mut jimage = None;
        let mut ct_sym = None;
        let mut boot_entries = Vec::new();
        let patch_roots = load_patches(options, &mut boot_entries)?;

        // Endorsed archives precede the platform. Extensions follow the
        // platform and precede the ordinary user class path.
        let mut extensions = Vec::new();
        if !options.boot_class_path.is_empty() {
            for p in &options.boot_class_path {
                if p.ends_with("lib/modules") && p.is_file() {
                    jimage = Some(Arc::new(JImageState::new(Image::from_file(p)?)));
                } else if jimage.is_some() {
                    push_path_source(p, &mut extensions, options.archive_target())?;
                } else {
                    push_path_source(p, &mut boot_entries, options.archive_target())?;
                }
            }
        } else if let Some(home) = &java_home {
            // Check `--release` historical `ct.sym` first (when targeting a release older than the host JDK or any release present in `ct.sym`).
            if let Some(release) = options.release {
                let ct_path = home.join("lib").join("ct.sym");
                if let Some(provider) = CtSymProvider::open(&ct_path, release)? {
                    ct_sym = Some(Arc::new(provider));
                } else if let Some(host_major) = detect_host_jdk_major(home)
                    && host_major != release.feature()
                {
                    return Err(Error::InvalidOption(format!(
                        "release version {release} not supported"
                    )));
                }
            }

            if ct_sym.is_none() {
                let modules_path = home.join("lib").join("modules");
                if modules_path.is_file() {
                    jimage = Some(Arc::new(JImageState::new(Image::from_file(&modules_path)?)));
                } else {
                    for jar in crate::options::legacy_jdk_archives(home, true) {
                        push_path_source(&jar, &mut boot_entries, options.archive_target())?;
                    }
                }
            }
        }

        let mut user = build_user_entries(options)?;
        user.entries.splice(..0, extensions);

        Self {
            jimage,
            ct_sym,
            boot_entries: Arc::from(boot_entries),
            patch_roots,
            observable: None,
            resolved_modules: AHashSet::new(),
            default_modules: std::sync::OnceLock::new(),
            exports: options.add_exports.clone(),
            module_path_modules: user.modules,
            duplicate_module: user.duplicate_module,
            source_roots: user.source_roots,
            user_entries: user.entries,
            boot_cache: Arc::new(DashMap::new()),
            user_cache: DashMap::new(),
            boot_symbol_cache: Arc::new(DashMap::with_hasher(RandomState::new())),
            user_symbol_cache: DashMap::with_hasher(RandomState::new()),
            module_exports_cache: DashMap::new(),
            java_home,
            release: options.release,
            no_system: options.no_system,
            has_boot_class_path: !options.boot_class_path.is_empty(),
        }
        .configure_modules(options)
    }

    /// Derive a new [`ClassPathIndex`] sharing immutable JDK/boot structures (`lib/modules`,
    /// `ct.sym`, `rt.jar`, and parsed JDK class cache) with fresh user classpath entries from
    /// `options`.
    ///
    /// # Errors
    ///
    /// Returns an error if any user classpath or module-path archive cannot be opened.
    pub fn with_user_classpath(&self, options: &CompilerOptions) -> Result<Self> {
        options.validate_release_platform(None)?;
        let java_home_changed = options.java_home.is_some() && options.java_home != self.java_home;
        if options.no_system
            || self.no_system
            || !options.boot_class_path.is_empty()
            || self.has_boot_class_path
            || !options.patch_modules.is_empty()
            || !self.patch_roots.is_empty()
            || options.release != self.release
            || java_home_changed
        {
            if options.java_home.is_none() && !options.no_system && self.java_home.is_some() {
                let mut rebuilt = options.clone();
                rebuilt.java_home.clone_from(&self.java_home);
                return Self::from_options(&rebuilt);
            }
            return Self::from_options(options);
        }
        let user = build_user_entries(options)?;
        Self {
            jimage: self.jimage.clone(),
            ct_sym: self.ct_sym.clone(),
            boot_entries: self.boot_entries.clone(),
            patch_roots: Vec::new(),
            observable: None,
            resolved_modules: AHashSet::new(),
            default_modules: std::sync::OnceLock::new(),
            exports: options.add_exports.clone(),
            module_path_modules: user.modules,
            duplicate_module: user.duplicate_module,
            source_roots: user.source_roots,
            user_entries: user.entries,
            boot_cache: self.boot_cache.clone(),
            user_cache: DashMap::new(),
            boot_symbol_cache: self.boot_symbol_cache.clone(),
            user_symbol_cache: DashMap::with_hasher(RandomState::new()),
            module_exports_cache: DashMap::new(),
            java_home: self.java_home.clone(),
            release: self.release,
            no_system: self.no_system,
            has_boot_class_path: self.has_boot_class_path,
        }
        .configure_modules(options)
    }

    /// Create an empty index (useful for unit tests without a JDK).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            jimage: None,
            ct_sym: None,
            boot_entries: Arc::from([]),
            patch_roots: Vec::new(),
            observable: None,
            resolved_modules: AHashSet::new(),
            default_modules: std::sync::OnceLock::new(),
            exports: Vec::new(),
            module_path_modules: AHashMap::new(),
            duplicate_module: None,
            source_roots: Vec::new(),
            user_entries: Vec::new(),
            boot_cache: Arc::new(DashMap::new()),
            user_cache: DashMap::new(),
            boot_symbol_cache: Arc::new(DashMap::with_hasher(RandomState::new())),
            user_symbol_cache: DashMap::with_hasher(RandomState::new()),
            module_exports_cache: DashMap::new(),
            java_home: None,
            release: None,
            no_system: true,
            has_boot_class_path: false,
        }
    }

    // A metadata-only index may inspect ambiguous paths. Reject them when resolving
    // explicit roots or starting a compilation, even if the duplicate is unused.
    pub(crate) fn validate_module_path(&self) -> Result<()> {
        if let Some(name) = &self.duplicate_module {
            return Err(Error::InvalidOption(format!(
                "duplicate module on application module path: {name}"
            )));
        }
        Ok(())
    }

    // Keep the shared class path immutable. A named requester can read a
    // different provider of the same class than the unnamed module can.
    pub(crate) fn for_reader(self: &Arc<Self>, reads: &AHashSet<String>) -> Arc<Self> {
        let priority =
            |entry: &ClassPathSource| !entry.module_name().is_some_and(|m| reads.contains(m));
        if self.module_path_modules.is_empty() || self.user_entries.is_sorted_by_key(priority) {
            return self.clone();
        }
        let mut view = self.shared_view();
        view.user_entries.sort_by_key(priority);
        Arc::new(view)
    }

    /// `ModulePackages` must also cover classes retained by a partial rebuild.
    pub(crate) fn collect_output_packages(
        &self,
        root: &Path,
        module: &str,
        packages: &mut AHashSet<String>,
    ) {
        if !self.user_entries.iter().any(|entry| {
            matches!(entry, ClassPathSource::Directory(dir)
                if dir.root == root && dir.module_name.as_deref() == Some(module))
        }) {
            return;
        }
        let mut pending = vec![(root.to_owned(), String::new())];
        while let Some((dir, package)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut has_class = false;
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str().filter(|s| !s.contains('.')) else {
                        continue;
                    };
                    let child = if package.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{package}/{name}")
                    };
                    pending.push((entry.path(), child));
                } else if !has_class && entry.path().extension().is_some_and(|e| e == "class") {
                    has_class = true;
                }
            }
            if has_class && !package.is_empty() {
                packages.insert(package);
            }
        }
    }

    /// Single-module compilations search their own previous output. The
    /// descriptor may have been written after the compiler was constructed.
    pub(crate) fn with_module_output(&self, dir: &Path, module: &str) -> Option<Arc<Self>> {
        let bytes = std::fs::read(dir.join("module-info.class")).ok()?;
        let info = BinaryClassInfo::parse(&bytes, None)?.module?;
        if info.name != module {
            return None;
        }
        let mut view = self.shared_view();
        let mut provider = DirectoryClassProvider::new(dir.to_owned());
        provider.module_name = Some(info.name);
        view.user_entries
            .insert(0, ClassPathSource::Directory(Arc::new(provider)));
        Some(Arc::new(view))
    }

    /// Share providers and boot caches without publishing speculative lookups.
    pub(crate) fn shared_view(&self) -> Self {
        Self {
            user_entries: self.user_entries.clone(),
            user_cache: DashMap::new(),
            user_symbol_cache: DashMap::with_hasher(RandomState::new()),
            module_exports_cache: DashMap::new(),
            default_modules: std::sync::OnceLock::new(),
            observable: self.observable.clone(),
            resolved_modules: self.resolved_modules.clone(),
            exports: self.exports.clone(),
            jimage: self.jimage.clone(),
            ct_sym: self.ct_sym.clone(),
            boot_entries: self.boot_entries.clone(),
            patch_roots: self.patch_roots.clone(),
            module_path_modules: self.module_path_modules.clone(),
            duplicate_module: self.duplicate_module.clone(),
            source_roots: self.source_roots.clone(),
            boot_cache: self.boot_cache.clone(),
            boot_symbol_cache: self.boot_symbol_cache.clone(),
            java_home: self.java_home.clone(),
            release: self.release,
            no_system: self.no_system,
            has_boot_class_path: self.has_boot_class_path,
        }
    }

    fn configure_modules(mut self, options: &CompilerOptions) -> Result<Self> {
        if options.release.is_some() && !options.add_exports.is_empty() {
            let system = self.system_modules();
            for export in &options.add_exports {
                if system.contains(&export.source_module) {
                    return Err(Error::InvalidOption(format!(
                        "exporting a package from system module {} is not allowed with --release",
                        export.source_module
                    )));
                }
            }
        }
        if !options.add_modules.is_empty() || !options.limit_modules.is_empty() {
            self.validate_module_path()?;
        }
        let mut roots = Vec::new();
        for root in &options.add_modules {
            match root.as_str() {
                "ALL-MODULE-PATH" => roots.extend(self.module_path_modules.keys().cloned()),
                "ALL-SYSTEM" => roots.extend(self.system_modules()),
                "ALL-DEFAULT" => {}
                _ => roots.push(root.clone()),
            }
        }
        for root in &roots {
            // Source roots are resolved later, through the invocation's VFS.
            if !self.has_module(root) && options.module_source_path.is_empty() {
                return Err(Error::InvalidOption(format!("module not found: {root}")));
            }
        }
        self.resolved_modules = self.module_closure(roots.clone());
        // Keep class path ordering for unresolved modules, but a resolved module owns
        // its packages ahead of the unnamed module. Preserve order within each group.
        if !self.module_path_modules.is_empty() && !self.resolved_modules.is_empty() {
            self.user_entries.sort_by_key(|entry| {
                !entry
                    .module_name()
                    .is_some_and(|m| self.resolved_modules.contains(m))
            });
        }
        if !options.limit_modules.is_empty() {
            roots.push("java.base".into());
            for name in &options.limit_modules {
                if !self.has_module(name) && options.module_source_path.is_empty() {
                    return Err(Error::InvalidOption(format!("module not found: {name}")));
                }
                roots.push(name.clone());
            }
            self.observable = Some(self.module_closure(roots));
        }
        Ok(self)
    }

    pub(crate) fn observable_module(&self, name: &str) -> bool {
        self.observable
            .as_ref()
            .is_none_or(|set| set.contains(name))
    }

    // Source roots are resolved with the invocation's VFS. Include their
    // binary and source dependencies without compiling unused limit roots.
    pub(crate) fn resolve_source_limits(
        &mut self,
        options: &CompilerOptions,
        mut requires: impl FnMut(&str) -> Result<Option<Vec<String>>>,
    ) -> Result<()> {
        let Some(mut allowed) = self.observable.take() else {
            return Ok(());
        };
        // Only limit roots expand the observable universe. A source module
        // explicitly added with --add-modules still obeys the limit.
        let mut reachable = self.module_closure(options.limit_modules.clone());
        let mut pending: Vec<_> = reachable.iter().cloned().collect();
        while let Some(name) = pending.pop() {
            if let Some(dependencies) = requires(&name)? {
                for dependency in self.module_closure(dependencies) {
                    if reachable.insert(dependency.clone()) {
                        pending.push(dependency);
                    }
                }
            } else if options.limit_modules.contains(&name) && !self.has_module(&name) {
                return Err(Error::InvalidOption(format!("module not found: {name}")));
            }
        }
        allowed.extend(reachable);
        self.observable = Some(allowed);
        Ok(())
    }

    // Only directory entries can change as a result of compiler output. Keep the
    // immutable JDK and archive indexes, but recheck user class lookup precedence.
    pub(crate) fn invalidate_outputs(&self) {
        let mut changed = false;
        for entry in &self.user_entries {
            if let ClassPathSource::Directory(dir) = entry {
                dir.root_listing.write().take();
                dir.nested_listings.clear();
                dir.all_classes.write().take();
                changed = true;
            }
        }
        if changed {
            self.user_cache.clear();
            self.user_symbol_cache.clear();
        }
    }

    pub(crate) fn automatic_peers(&self, name: &str) -> impl Iterator<Item = &String> {
        let automatic = matches!(self.module_path_modules.get(name), Some(None));
        self.module_path_modules
            .iter()
            .filter_map(move |(peer, info)| {
                (automatic && info.is_none() && self.has_module(peer)).then_some(peer)
            })
    }

    fn system_modules(&self) -> Vec<String> {
        if let Some(ct) = &self.ct_sym {
            ct.modules.keys().cloned().collect()
        } else if let Some(jimg) = &self.jimage {
            jimg.image
                .module_names()
                .unwrap_or_default()
                .into_iter()
                .collect()
        } else {
            Vec::new()
        }
    }

    fn default_root(&self, name: &str) -> bool {
        self.load_module_info(name).is_some_and(|info| {
            !info.do_not_resolve_by_default && info.exports.iter().any(|e| e.to.is_empty())
        })
    }

    pub(crate) fn unnamed_split_package(&self) -> Option<(String, String, String)> {
        if !self
            .module_path_modules
            .keys()
            .any(|m| self.resolved_modules.contains(m))
        {
            return None;
        }
        let mut modules: Vec<_> = self.resolved_modules.iter().collect();
        modules.sort();
        let mut owners = AHashMap::new();
        for module in modules {
            let packages = self.direct_exports(module, None);
            for package in packages {
                if let Some(previous) = owners.insert(package.clone(), module) {
                    return Some((package, previous.clone(), module.clone()));
                }
                if let ClassModule::Named(other) = self.package_module(&package)
                    && other != *module
                    && self.exported_to(&other, &package, None)
                {
                    return Some((package, other, module.clone()));
                }
            }
        }
        None
    }

    pub(crate) fn resolved_for_unnamed(&self, owner: &str) -> bool {
        if self.resolved_modules.contains(owner) {
            return true;
        }
        if self.module_path_modules.contains_key(owner) {
            return false;
        }
        // Pre-JPMS release signatures have no module descriptors. Check ordinary
        // roots directly so small compilations need not enumerate the JDK image.
        if self.ct_sym.as_ref().is_some_and(|ct| ct.modules.is_empty()) || self.default_root(owner)
        {
            return true;
        }
        self.default_modules
            .get_or_init(|| {
                let roots = self
                    .system_modules()
                    .into_iter()
                    .filter(|m| self.default_root(m))
                    .collect();
                self.module_closure(roots)
            })
            .contains(owner)
    }

    fn module_closure(&self, mut roots: Vec<String>) -> AHashSet<String> {
        let mut seen = AHashSet::new();
        while let Some(name) = roots.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(module) = self.load_module_info(&name) {
                roots.extend(
                    module
                        .requires
                        .iter()
                        .filter(|r| r.flags & 0x40 == 0)
                        .map(|r| r.module.clone()),
                );
            } else if self.module_path_modules.contains_key(&name) {
                // Resolving one automatic module resolves the other observable automatic modules.
                roots.extend(
                    self.module_path_modules
                        .iter()
                        .filter(|(_, info)| info.is_none())
                        .map(|(n, _)| n.clone()),
                );
            }
        }
        seen
    }

    pub(crate) fn has_export_override_for(&self, owner: &str, target: Option<&str>) -> bool {
        !self.exports.is_empty()
            && self.exports.iter().any(|e| {
                e.source_module == owner
                    && e.target_module
                        .split(',')
                        .any(|t| t == target.unwrap_or("ALL-UNNAMED"))
            })
    }

    pub(crate) fn export_override(&self, owner: &str, package: &str, target: Option<&str>) -> bool {
        self.exports.iter().any(|e| {
            e.source_module == owner
                && e.package.replace('.', "/") == package
                && e.target_module
                    .split(',')
                    .any(|t| t == target.unwrap_or("ALL-UNNAMED"))
        })
    }

    pub(crate) fn exported_to(&self, owner: &str, package: &str, target: Option<&str>) -> bool {
        if target.is_none() && !self.resolved_for_unnamed(owner) {
            return false;
        }
        if target == Some(owner) {
            return true;
        }
        if self
            .observable
            .as_ref()
            .is_some_and(|set| !set.contains(owner))
        {
            return false;
        }
        if !self.exports.is_empty() && self.export_override(owner, package, target) {
            return true;
        }
        if let Some(cached) = self.module_exports_cache.get(owner) {
            return cached.as_ref().is_none_or(|exports_map| {
                exports_map.get(package).is_some_and(|to| {
                    to.is_empty() || target.is_some_and(|t| to.iter().any(|n| n == t))
                })
            });
        }
        let built = self.load_module_info(owner).map(|info| {
            let mut map: AHashMap<String, Vec<String>> =
                AHashMap::with_capacity(info.exports.len());
            for e in &info.exports {
                map.entry(e.package.clone())
                    .and_modify(|existing| {
                        if existing.is_empty() || e.to.is_empty() {
                            existing.clear();
                        } else {
                            existing.extend(e.to.iter().cloned());
                        }
                    })
                    .or_insert_with(|| e.to.clone());
            }
            Arc::new(map)
        });
        let allowed = built.as_ref().is_none_or(|exports_map| {
            exports_map.get(package).is_some_and(|to| {
                to.is_empty() || target.is_some_and(|t| to.iter().any(|n| n == t))
            })
        });
        self.module_exports_cache.insert(owner.to_string(), built);
        allowed
    }

    /// Return the owning JPMS module of a binary class without parsing `.class` bytecode
    /// whenever metadata is already indexed in `ct.sym`, `jimage`, or caches.
    pub(crate) fn module_of_class(&self, internal_name: &str) -> ClassModule {
        if !self.patch_roots.is_empty()
            && sources_have_class(&self.boot_entries, internal_name)
            && let Some(owner) = self
                .lookup_class_symbol_str(internal_name)
                .and_then(|c| c.module_name.clone())
        {
            return ClassModule::Named(owner);
        }
        if let Some(sym) = Symbol::lookup(internal_name) {
            if let Some(entry) = self.boot_symbol_cache.get(&sym) {
                return match &entry.module_name {
                    Some(m) => ClassModule::Named(m.clone()),
                    None => ClassModule::Unnamed,
                };
            }
            if let Some(entry) = self.user_symbol_cache.get(&sym) {
                return match &entry.module_name {
                    Some(m) => ClassModule::Named(m.clone()),
                    None => ClassModule::Unnamed,
                };
            }
        }
        if let Some(entry) = self.boot_cache.get(internal_name) {
            return match &entry.module_name {
                Some(m) => ClassModule::Named(m.clone()),
                None => ClassModule::Unnamed,
            };
        }
        if let Some(entry) = self.user_cache.get(internal_name) {
            return match &entry.module_name {
                Some(m) => ClassModule::Named(m.clone()),
                None => ClassModule::Unnamed,
            };
        }
        if let Some(ct) = &self.ct_sym
            && let Some((mod_name, _)) = ct.entries.get(internal_name)
        {
            if self
                .observable
                .as_ref()
                .is_some_and(|set| !set.contains(mod_name))
            {
                return ClassModule::NotFound;
            }
            return ClassModule::Named(mod_name.clone());
        }
        if let Some(jimg) = &self.jimage
            && jimg.indexed.load(Ordering::Acquire)
            && let Some(full_path) = jimg.classes.read().get(internal_name)
            && let Some(mod_name) = full_path
                .strip_prefix('/')
                .and_then(|s| s.split('/').next())
        {
            if self
                .observable
                .as_ref()
                .is_some_and(|set| !set.contains(mod_name))
            {
                return ClassModule::NotFound;
            }
            return ClassModule::Named(mod_name.to_string());
        }
        match self.load_class_symbol_str(internal_name) {
            None => ClassModule::NotFound,
            Some(c) => match &c.module_name {
                Some(m) => ClassModule::Named(m.clone()),
                None => ClassModule::Unnamed,
            },
        }
    }

    /// Return the owning JPMS module (`Named`, `Unnamed`, or `NotFound`) for `package_internal`
    /// in `O(1)` using the `JImage` `/packages` tree without triggering a full 30,000-entry
    /// `JImage` index scan.
    #[expect(
        clippy::too_many_lines,
        reason = "Resolves owning JPMS module across patch-module, JImage, ct.sym, and modular JARs"
    )]
    pub(crate) fn package_module(&self, package_internal: &str) -> ClassModule {
        for entry in self.boot_entries.iter() {
            match entry {
                ClassPathSource::Directory(dir) => {
                    let has_cls = if package_internal.is_empty() {
                        dir.root_listing().is_some_and(|l| !l.classes.is_empty())
                    } else {
                        dir.nested_listing(package_internal)
                            .is_some_and(|l| !l.classes.is_empty())
                    };
                    if has_cls {
                        return match dir.module_name.as_ref() {
                            Some(m)
                                if self.observable.as_ref().is_none_or(|obs| obs.contains(m)) =>
                            {
                                ClassModule::Named(m.clone())
                            }
                            Some(_) => ClassModule::NotFound,
                            None => ClassModule::Unnamed,
                        };
                    }
                }
                ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                    if jar
                        .packages
                        .get(package_internal)
                        .is_some_and(|v| !v.is_empty())
                    {
                        return match jar.module_name.as_ref() {
                            Some(m)
                                if self.observable.as_ref().is_none_or(|obs| obs.contains(m)) =>
                            {
                                ClassModule::Named(m.clone())
                            }
                            Some(_) => ClassModule::NotFound,
                            None => ClassModule::Unnamed,
                        };
                    }
                }
            }
        }
        if let Some(ct) = &self.ct_sym {
            if let Some(first) = ct.packages.get(package_internal).and_then(|v| v.first())
                && let Some((mod_name, _)) = ct.entries.get(first)
                && self
                    .observable
                    .as_ref()
                    .is_none_or(|obs| obs.contains(mod_name))
            {
                return ClassModule::Named(mod_name.clone());
            }
        } else if let Some(jimg) = &self.jimage
            && !package_internal.is_empty()
        {
            if jimg.indexed.load(Ordering::Acquire) {
                if let Some(first) = jimg
                    .packages
                    .read()
                    .get(package_internal)
                    .and_then(|v| v.first())
                    .cloned()
                    && let Some(full_path) = jimg.classes.read().get(&first)
                    && let Some(mod_name) = full_path
                        .strip_prefix('/')
                        .and_then(|s| s.split('/').next())
                    && self
                        .observable
                        .as_ref()
                        .is_none_or(|obs| obs.contains(mod_name))
                {
                    return ClassModule::Named(mod_name.to_string());
                }
            } else if jimg.has_packages_tree {
                if let Some(mods) = jimg.lookup_package_modules(package_internal) {
                    for (mod_name, is_empty) in mods.iter() {
                        if !is_empty
                            && self
                                .observable
                                .as_ref()
                                .is_none_or(|obs| obs.contains(mod_name))
                        {
                            return ClassModule::Named(mod_name.clone());
                        }
                    }
                }
            } else if let Some(binary) = self.first_package_class(package_internal) {
                return self.module_of_class(&binary);
            }
        }
        for entry in &self.user_entries {
            match entry {
                ClassPathSource::Directory(dir) => {
                    let has_cls = if package_internal.is_empty() {
                        dir.root_listing().is_some_and(|l| !l.classes.is_empty())
                    } else {
                        dir.nested_listing(package_internal)
                            .is_some_and(|l| !l.classes.is_empty())
                    };
                    if has_cls {
                        return match dir.module_name.as_ref() {
                            Some(m)
                                if self.observable.as_ref().is_none_or(|obs| obs.contains(m)) =>
                            {
                                ClassModule::Named(m.clone())
                            }
                            Some(_) => continue,
                            None => ClassModule::Unnamed,
                        };
                    }
                }
                ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                    if jar
                        .packages
                        .get(package_internal)
                        .is_some_and(|v| !v.is_empty())
                    {
                        return match jar.module_name.as_ref() {
                            Some(m)
                                if self.observable.as_ref().is_none_or(|obs| obs.contains(m)) =>
                            {
                                ClassModule::Named(m.clone())
                            }
                            Some(_) => continue,
                            None => ClassModule::Unnamed,
                        };
                    }
                }
            }
        }
        ClassModule::NotFound
    }

    /// Return the owning named JPMS module for `package_internal` (if any binary class exists
    /// in that package inside a named module) in `O(1)` using the `JImage` `/packages` tree
    /// without triggering a full 30,000-entry `JImage` index scan.
    pub(crate) fn named_package_owner(&self, package_internal: &str) -> Option<String> {
        match self.package_module(package_internal) {
            ClassModule::Named(owner) => Some(owner),
            ClassModule::Unnamed | ClassModule::NotFound => None,
        }
    }

    /// Return `true` if binary module `owner` contains at least one class in `package_internal`,
    /// without triggering a full `JImage` index scan when `/packages` metadata is available.
    pub(crate) fn module_has_package(&self, owner: &str, package_internal: &str) -> bool {
        if self
            .observable
            .as_ref()
            .is_some_and(|obs| !obs.contains(owner))
        {
            return false;
        }
        for entry in self.boot_entries.iter().chain(self.user_entries.iter()) {
            match entry {
                ClassPathSource::Directory(dir) if dir.module_name.as_deref() == Some(owner) => {
                    let has_cls = if package_internal.is_empty() {
                        dir.root_listing().is_some_and(|l| !l.classes.is_empty())
                    } else {
                        dir.nested_listing(package_internal)
                            .is_some_and(|l| !l.classes.is_empty())
                    };
                    if has_cls {
                        return true;
                    }
                }
                ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar)
                    if jar.module_name.as_deref() == Some(owner)
                        && jar
                            .packages
                            .get(package_internal)
                            .is_some_and(|v| !v.is_empty()) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        if let Some(ct) = &self.ct_sym {
            if let Some(classes) = ct.packages.get(package_internal) {
                return classes
                    .iter()
                    .any(|name| ct.entries.get(name).is_some_and(|(m, _)| m == owner));
            }
            return false;
        }
        if let Some(jimg) = &self.jimage
            && !package_internal.is_empty()
        {
            if jimg.indexed.load(Ordering::Acquire) {
                if let Some(classes) = jimg.packages.read().get(package_internal) {
                    let cls_map = jimg.classes.read();
                    return classes.iter().any(|name| {
                        cls_map
                            .get(name)
                            .and_then(|p| p.strip_prefix('/'))
                            .and_then(|p| p.split('/').next())
                            == Some(owner)
                    });
                }
                return false;
            }
            if jimg.has_packages_tree {
                if let Some(mods) = jimg.lookup_package_modules(package_internal) {
                    return mods.iter().any(|(m, is_empty)| !is_empty && m == owner);
                }
                return false;
            }
            return self.list_package_classes(package_internal).iter().any(
                |name| matches!(self.module_of_class(name), ClassModule::Named(m) if m == owner),
            );
        }
        false
    }

    /// Return any single binary class internal name inside `package_internal` without allocating
    /// the full sorted package listing.
    pub(crate) fn first_package_class(&self, package_internal: &str) -> Option<String> {
        if self.observable.is_none() {
            if let Some(ct) = &self.ct_sym
                && let Some(first) = ct.packages.get(package_internal).and_then(|v| v.first())
            {
                return Some(first.clone());
            }
            if let Some(jimg) = &self.jimage
                && jimg.indexed.load(Ordering::Acquire)
                && let Some(first) = jimg
                    .packages
                    .read()
                    .get(package_internal)
                    .and_then(|v| v.first())
            {
                return Some(first.clone());
            }
        }
        self.list_package_classes(package_internal)
            .into_iter()
            .next()
    }

    /// Read the main manifest section, including folded lines. A plain archive
    /// has an effective version ceiling of zero for both source and class entries.
    pub(crate) fn archive_manifest<R: Read + std::io::Seek>(
        archive: &mut ZipArchive<R>,
        target: u16,
    ) -> (u16, Option<String>, String) {
        let mut ceiling = 0;
        let mut automatic_module_name = None;
        let mut manifest_class_path = String::new();
        let mut text = String::new();
        if let Ok(mut file) = archive.by_name("META-INF/MANIFEST.MF")
            && file.read_to_string(&mut text).is_ok()
        {
            let main = text.replace("\r\n", "\n").replace("\n ", "");
            for line in main.lines().take_while(|line| !line.is_empty()) {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim();
                if key.eq_ignore_ascii_case("Multi-Release") {
                    ceiling = if value.eq_ignore_ascii_case("true") {
                        target
                    } else {
                        0
                    };
                } else if key.eq_ignore_ascii_case("Class-Path") {
                    value.clone_into(&mut manifest_class_path);
                } else if key.eq_ignore_ascii_case("Automatic-Module-Name") {
                    automatic_module_name = Some(value.to_owned());
                }
            }
        }
        (ceiling, automatic_module_name, manifest_class_path)
    }

    pub(crate) fn versioned_entry(name: &str, target: u16) -> Option<(u16, &str)> {
        let (level, logical) = if let Some(rest) = name.strip_prefix("META-INF/versions/") {
            let (level, logical) = rest.split_once('/')?;
            let level = level.parse::<u16>().ok()?;
            if !(9..=target).contains(&level) {
                return None;
            }
            (level, logical)
        } else {
            (0, name)
        };
        (!logical.starts_with("META-INF/")).then_some((level, logical))
    }

    /// Use the selected entry's timestamp, including for a multi-release JAR.
    pub(crate) fn entry_modified<R: Read + std::io::Seek>(
        archive: &mut ZipArchive<R>,
        index: usize,
    ) -> Option<std::time::SystemTime> {
        use std::time::{Duration, UNIX_EPOCH};
        use zip::extra_fields::ExtraField;

        let entry = archive.by_index_raw(index).ok()?;
        for field in entry.extra_data_fields() {
            match field {
                ExtraField::ExtendedTimestamp(t) if let Some(seconds) = t.mod_time() => {
                    return Some(UNIX_EPOCH + Duration::from_secs(u64::from(seconds)));
                }
                ExtraField::Ntfs(t)
                    if let Some(ticks) = t.mtime().checked_sub(116_444_736_000_000_000) =>
                {
                    return Some(
                        UNIX_EPOCH
                            + Duration::from_secs(ticks / 10_000_000)
                            + Duration::from_nanos((ticks % 10_000_000) * 100),
                    );
                }
                _ => {}
            }
        }
        Self::dos_modified(entry.last_modified()?)
    }

    // DOS timestamps represent local civil time. Apply the offset in effect
    // on the entry's date. TimeZone::system falls back to UTC if unavailable.
    #[cfg(not(target_family = "wasm"))]
    fn dos_modified(date: zip::DateTime) -> Option<std::time::SystemTime> {
        let civil = jiff::civil::DateTime::new(
            i16::try_from(date.year()).ok()?,
            i8::try_from(date.month()).ok()?,
            i8::try_from(date.day()).ok()?,
            i8::try_from(date.hour()).ok()?,
            i8::try_from(date.minute()).ok()?,
            i8::try_from(date.second()).ok()?,
            0,
        )
        .ok()?;
        let local = civil.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
        local.timestamp().try_into().ok()
    }

    // WebAssembly has no system time zone provider. Interpret civil time as UTC.
    #[cfg(target_family = "wasm")]
    fn dos_modified(date: zip::DateTime) -> Option<std::time::SystemTime> {
        use std::time::{Duration, UNIX_EPOCH};

        let leap = |year: u16| {
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
        };
        let days_before_month = [0u64, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let days = (1970..date.year())
            .map(|year| 365 + u64::from(leap(year)))
            .sum::<u64>()
            + days_before_month.get(usize::from(date.month()).checked_sub(1)?)?
            + u64::from(date.month() > 2 && leap(date.year()))
            + u64::from(date.day()).checked_sub(1)?;
        let seconds = days * 86_400
            + u64::from(date.hour()) * 3600
            + u64::from(date.minute()) * 60
            + u64::from(date.second());
        Some(UNIX_EPOCH + Duration::from_secs(seconds))
    }

    fn source_modified(entry: &ClassPathSource, name: &str) -> Option<std::time::SystemTime> {
        match entry {
            ClassPathSource::Directory(dir) if dir.has_class(name) => dir
                .root
                .join(format!("{name}.class"))
                .metadata()
                .ok()?
                .modified()
                .ok(),
            ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                let &idx = jar.entries.get(name)?;
                Self::entry_modified(&mut jar.archive.lock(), idx)
            }
            ClassPathSource::Directory(_) => None,
        }
    }

    pub(crate) fn class_modified(
        &self,
        name: &str,
        owner: Symbol,
    ) -> Option<std::time::SystemTime> {
        if !owner.is_empty() {
            let owner_str = owner.as_str();
            let entry = self
                .boot_entries
                .iter()
                .chain(&self.user_entries)
                .find(|entry| entry.module_name() == Some(owner_str) && entry.has_class(name))?;
            return Self::source_modified(entry, name);
        }
        if let Some(entry) = self.boot_entries.iter().find(|entry| entry.has_class(name)) {
            return Self::source_modified(entry, name);
        }
        let entry = self.user_source(name)?;
        Self::source_modified(entry, name)
    }

    /// Return the resolved `JAVA_HOME`, if any.
    #[must_use]
    pub fn java_home(&self) -> Option<&Path> {
        self.java_home.as_deref()
    }

    // Resolution chooses a module for a package before looking up the class.
    // An exported package cannot be supplemented from the unnamed module.
    fn user_source(&self, name: &str) -> Option<&ClassPathSource> {
        let entry = self.user_entries.iter().find(|src| src.has_class(name))?;
        if entry.module_name().is_none()
            && !self.resolved_modules.is_empty()
            && let Some((pkg, _)) = name.rsplit_once('/')
            && let Some(owner) = self.named_package_owner(pkg)
            && self.exported_to(&owner, pkg, None)
        {
            return None;
        }
        Some(entry)
    }

    /// Only binaries visible to this compilation can supersede a source by timestamp.
    pub(crate) fn has_binary_for_source(&self, name: &str, owner: Symbol) -> bool {
        if !owner.is_empty() {
            return matches!(self.module_of_class(name), ClassModule::Named(m) if m == owner.as_str());
        }
        self.has_class(name)
            && (self.module_path_modules.is_empty()
                || self
                    .user_source(name)
                    .and_then(ClassPathSource::module_name)
                    .is_none_or(|module| self.resolved_for_unnamed(module)))
    }

    pub(crate) fn has_user_class(&self, name: Symbol) -> bool {
        !self.user_entries.is_empty()
            && !self.boot_symbol_cache.contains_key(&name)
            && (self.user_symbol_cache.contains_key(&name)
                || self.user_source(name.as_str()).is_some())
    }

    /// Return `true` if a binary class with `internal_name` exists in the classpath or JDK
    /// without parsing `.class` bytecode or mutating the class cache.
    #[must_use]
    pub fn has_class(&self, internal_name: &str) -> bool {
        if self.observable.is_some() {
            return self.load_class_symbol_str(internal_name).is_some();
        }
        if let Some(sym) = Symbol::lookup(internal_name)
            && (self.boot_symbol_cache.contains_key(&sym)
                || self.user_symbol_cache.contains_key(&sym))
        {
            return true;
        }
        if self.boot_cache.contains_key(internal_name)
            || self.user_cache.contains_key(internal_name)
        {
            return true;
        }
        if sources_have_class(&self.boot_entries, internal_name) {
            return self.lookup_class_symbol_str(internal_name).is_some();
        }
        if let Some(ct) = &self.ct_sym {
            if ct.entries.contains_key(internal_name) {
                return true;
            }
        } else if let Some(jimg) = &self.jimage
            && let Some((pkg, _)) = internal_name.rsplit_once('/')
            && jimage_has_class(jimg, internal_name, pkg)
        {
            return true;
        }
        self.user_source(internal_name).is_some()
    }

    /// Look up a binary class directly as a pre-indexed [`ClassSymbol`] (skipping intermediate
    /// [`BinaryClassInfo`] allocation and sharing boot/JDK symbols across compilations).
    #[must_use]
    pub(crate) fn load_class_symbol(&self, internal_name: Symbol) -> Option<Arc<ClassSymbol>> {
        let class = self.lookup_class_symbol(internal_name)?;
        if let Some(modules) = &self.observable
            && let Some(owner) = &class.module_name
            && !modules.contains(owner)
        {
            return None;
        }
        Some(class)
    }

    /// Look up a binary class by `&str` directly as a [`ClassSymbol`] without interning misses.
    #[must_use]
    pub(crate) fn load_class_symbol_str(&self, internal_name: &str) -> Option<Arc<ClassSymbol>> {
        let class = self.lookup_class_symbol_str(internal_name)?;
        if let Some(modules) = &self.observable
            && let Some(owner) = &class.module_name
            && !modules.contains(owner)
        {
            return None;
        }
        Some(class)
    }

    fn lookup_class_symbol(&self, internal_name: Symbol) -> Option<Arc<ClassSymbol>> {
        if let Some(entry) = self.boot_symbol_cache.get(&internal_name) {
            return Some(Arc::clone(entry.value()));
        }
        if let Some(entry) = self.user_symbol_cache.get(&internal_name) {
            return Some(Arc::clone(entry.value()));
        }
        self.load_uncached_symbol(internal_name.as_str())
    }

    fn lookup_class_symbol_str(&self, internal_name: &str) -> Option<Arc<ClassSymbol>> {
        if let Some(sym) = Symbol::lookup(internal_name) {
            return self.lookup_class_symbol(sym);
        }
        self.load_uncached_symbol(internal_name)
    }

    fn load_uncached_symbol(&self, internal_name: &str) -> Option<Arc<ClassSymbol>> {
        let (cls, cache) = match self.load_boot_or_jdk_with(internal_name, parse_class_symbol) {
            LoadOutcome::Loaded(cls) => (cls, &*self.boot_symbol_cache),
            LoadOutcome::Invalid => return None,
            LoadOutcome::NotFound => (
                self.user_source(internal_name)?
                    .load_with(internal_name, parse_class_symbol)?,
                &self.user_symbol_cache,
            ),
        };
        // Check this_class before publishing the symbol under either name.
        if cls.internal_name.as_str() != internal_name {
            return None;
        }
        let key = cls.internal_name;
        let arc = Arc::new(cls);
        cache.insert(key, Arc::clone(&arc));
        Some(arc)
    }

    /// Look up a binary class by JVM internal name (e.g. `"java/lang/String"` or `"java/util/Map$Entry"`).
    ///
    /// Searches boot/JDK classes before user classpath entries so `java.*` lookups never hit `.`.
    #[must_use]
    pub fn load_class(&self, internal_name: &str) -> Option<Arc<BinaryClassInfo>> {
        let class = self.lookup_class(internal_name)?;
        if let Some(modules) = &self.observable
            && let Some(owner) = &class.module_name
            && !modules.contains(owner)
        {
            return None;
        }
        Some(class)
    }

    // Shared JDK caches are independent of each compilation's module restrictions.
    fn lookup_class(&self, internal_name: &str) -> Option<Arc<BinaryClassInfo>> {
        if let Some(entry) = self.boot_cache.get(internal_name) {
            return Some(entry.clone());
        }
        if let Some(entry) = self.user_cache.get(internal_name) {
            return Some(entry.clone());
        }
        let (info, cache) = match self.load_boot_or_jdk_with(internal_name, BinaryClassInfo::parse)
        {
            LoadOutcome::Loaded(info) => (info, &*self.boot_cache),
            LoadOutcome::Invalid => return None,
            LoadOutcome::NotFound => (
                self.user_source(internal_name)?
                    .load_with(internal_name, BinaryClassInfo::parse)?,
                &self.user_cache,
            ),
        };
        if info.internal_name != internal_name {
            return None;
        }
        let arc = Arc::new(info);
        cache.insert(internal_name.to_string(), arc.clone());
        Some(arc)
    }

    pub(crate) fn has_boot_object(&self) -> bool {
        matches!(
            self.load_boot_or_jdk_with("java/lang/Object", parse_class_symbol),
            LoadOutcome::Loaded(object) if object.internal_name == Symbol::OBJECT
        )
    }

    pub(crate) fn platform_version(&self) -> Option<u16> {
        self.java_home().and_then(detect_host_jdk_major)
    }

    fn load_boot_or_jdk_with<T>(
        &self,
        internal_name: &str,
        parse: fn(&[u8], Option<String>) -> Option<T>,
    ) -> LoadOutcome<T> {
        match load_from_sources_with(&self.boot_entries, internal_name, parse) {
            LoadOutcome::NotFound => {}
            outcome => return outcome,
        }
        if let Some(ct) = &self.ct_sym {
            return ct.load_outcome(internal_name, parse);
        }
        if let Some(jimg) = &self.jimage {
            let Some((pkg, _)) = internal_name.rsplit_once('/') else {
                return LoadOutcome::NotFound;
            };
            if jimg.indexed.load(Ordering::Acquire) {
                let Some(full_path) = jimg.classes.read().get(internal_name).cloned() else {
                    return LoadOutcome::NotFound;
                };
                if let Ok(resource) = jimg.image.get_resource(&full_path) {
                    let mod_name = full_path
                        .strip_prefix('/')
                        .and_then(|s| s.split('/').next())
                        .map(str::to_string);
                    return parse(resource.data(), mod_name)
                        .map_or(LoadOutcome::Invalid, LoadOutcome::Loaded);
                }
                return LoadOutcome::Invalid;
            }
            let base_res = format!("/java.base/{internal_name}.class");
            if let Ok(resource) = jimg.image.get_resource(&base_res) {
                return parse(resource.data(), Some("java.base".to_string()))
                    .map_or(LoadOutcome::Invalid, LoadOutcome::Loaded);
            }
            if is_java_base_exclusive_package(pkg) {
                return LoadOutcome::NotFound;
            }
            if jimg.has_packages_tree {
                if let Some(mods) = jimg.lookup_package_modules(pkg) {
                    for (mod_name, is_empty) in mods.iter() {
                        if !is_empty && mod_name != "java.base" {
                            let res = format!("/{mod_name}/{internal_name}.class");
                            if let Ok(resource) = jimg.image.get_resource(&res) {
                                return parse(resource.data(), Some(mod_name.clone()))
                                    .map_or(LoadOutcome::Invalid, LoadOutcome::Loaded);
                            }
                        }
                    }
                }
                return LoadOutcome::NotFound;
            }
            let pkg_res = format!("/packages/{}", pkg.replace('/', "."));
            if jimg.image.get_resource(&pkg_res).is_err() {
                return LoadOutcome::NotFound;
            }
            jimg.ensure_indexed();
            let Some(full_path) = jimg.classes.read().get(internal_name).cloned() else {
                return LoadOutcome::NotFound;
            };
            if let Ok(resource) = jimg.image.get_resource(&full_path) {
                let mod_name = full_path
                    .strip_prefix('/')
                    .and_then(|s| s.split('/').next())
                    .map(str::to_string);
                return parse(resource.data(), mod_name)
                    .map_or(LoadOutcome::Invalid, LoadOutcome::Loaded);
            }
            return LoadOutcome::Invalid;
        }
        LoadOutcome::NotFound
    }

    /// List all known binary class internal names directly inside `package_internal` (e.g. `"java/util"`).
    /// Used for wildcard imports (`import java.util.*;`) and LSP completions.
    #[must_use]
    pub fn list_package_classes(&self, package_internal: &str) -> Vec<String> {
        let mut results = BTreeSet::new();

        collect_package_classes_from_sources(&self.boot_entries, package_internal, &mut results);

        if let Some(ct) = &self.ct_sym {
            if let Some(list) = ct.packages.get(package_internal) {
                results.extend(list.iter().cloned());
            }
        } else if let Some(jimg) = &self.jimage
            && !package_internal.is_empty()
            && jimg
                .image
                .get_resource(&format!("/packages/{}", package_internal.replace('/', ".")))
                .is_ok()
        {
            jimg.ensure_indexed();
            if let Some(list) = jimg.packages.read().get(package_internal) {
                results.extend(list.iter().cloned());
            }
        }

        collect_package_classes_from_sources(&self.user_entries, package_internal, &mut results);

        if self.observable.is_some() {
            results.retain(|item| self.has_class(item));
        }
        results.into_iter().collect()
    }

    /// Return all packages exported (unqualified) by `module_name` and its transitive dependencies
    /// (used for JEP 511 `import module M;` and implicit `import module java.base;` in JEP 512).
    #[must_use]
    pub fn module_exported_packages(&self, module_name: &str) -> Vec<String> {
        let mut visited = BTreeSet::new();
        let mut packages = BTreeSet::new();
        self.collect_module_exports(module_name, &mut visited, &mut packages);
        packages.into_iter().collect()
    }

    pub(crate) fn direct_exports(&self, module: &str, reader: Option<&str>) -> Vec<String> {
        if let Some(info) = self.load_module_info(module) {
            return info
                .exports
                .iter()
                .filter(|e| {
                    e.to.is_empty() || reader.is_some_and(|target| e.to.iter().any(|t| t == target))
                })
                .map(|e| e.package.clone())
                .collect();
        }
        // Automatic modules export every package.
        let mut packages = Vec::new();
        for entry in &self.user_entries {
            if let ClassPathSource::Jar(jar) = entry
                && jar.module_name.as_deref() == Some(module)
            {
                packages.extend(jar.packages.keys().filter(|p| !p.is_empty()).cloned());
            }
        }
        packages.sort();
        packages
    }

    fn collect_module_exports(
        &self,
        module_name: &str,
        visited: &mut BTreeSet<String>,
        packages: &mut BTreeSet<String>,
    ) {
        if !visited.insert(module_name.to_string()) {
            return;
        }
        packages.extend(self.direct_exports(module_name, None));
        let Some(info) = self.load_module_info(module_name) else {
            return;
        };
        for req in &info.requires {
            // `ACC_TRANSITIVE = 0x0020`
            if (req.flags & 0x0020) != 0 {
                self.collect_module_exports(&req.module, visited, packages);
            }
        }
    }

    /// Load a binary `module-info.class` descriptor for `module_name`.
    #[must_use]
    pub fn load_module_info(&self, module_name: &str) -> Option<Arc<BinaryModuleInfo>> {
        if self
            .observable
            .as_ref()
            .is_some_and(|set| !set.contains(module_name))
        {
            return None;
        }
        if let Some(Some(info)) = self.module_path_modules.get(module_name) {
            return Some(info.clone());
        }
        if let Some(ct) = &self.ct_sym {
            return ct.load_module(module_name);
        }
        if let Some(jimg) = &self.jimage {
            if let Some(cached) = jimg.modules.read().get(module_name) {
                return Some(cached.clone());
            }
            let path = format!("/{module_name}/module-info.class");
            if let Ok(res) = jimg.image.get_resource(&path)
                && let Some(class_info) =
                    BinaryClassInfo::parse(res.data(), Some(module_name.to_string()))
                && let Some(mod_info) = class_info.module
            {
                let arc = Arc::new(mod_info);
                jimg.modules
                    .write()
                    .insert(module_name.to_string(), arc.clone());
                return Some(arc);
            }
        }
        None
    }

    /// Return `true` if `module_name` exists on `--module-path`, in `ct.sym`, or in the JDK `JImage`.
    #[must_use]
    pub fn has_module(&self, module_name: &str) -> bool {
        if self
            .observable
            .as_ref()
            .is_some_and(|set| !set.contains(module_name))
        {
            return false;
        }
        if self.module_path_modules.contains_key(module_name) {
            return true;
        }
        if let Some(ct) = &self.ct_sym {
            return ct.modules.contains_key(module_name);
        }
        if let Some(jimg) = &self.jimage {
            if jimg.modules.read().contains_key(module_name) {
                return true;
            }
            let path = format!("/{module_name}/module-info.class");
            return jimg.image.get_resource(&path).is_ok();
        }
        // JDK-less / Java 8 fallback: treat `java.base` as present.
        module_name == "java.base"
    }

    /// Return `true` if `prefix` (e.g., `"org"`, `"org/w3c"`, `"java/lang"`) is a valid package or
    /// intermediate package prefix on the classpath/JDK.
    #[must_use]
    pub fn has_package_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() {
            return false;
        }
        if prefix == "java" || prefix == "java/lang" {
            return true;
        }
        if sources_have_package_prefix(&self.boot_entries, prefix) {
            return true;
        }
        if let Some(ct) = &self.ct_sym {
            if ct.package_prefixes.contains(prefix) {
                return true;
            }
        } else if let Some(jimg) = &self.jimage {
            if !jimg.indexed.load(Ordering::Acquire) {
                if matches!(prefix, "java" | "javax" | "jdk" | "sun" | "com" | "org") {
                    return true;
                }
                if jimg.has_packages_tree {
                    return jimg.lookup_package_modules(prefix).is_some()
                        || sources_have_package_prefix(&self.user_entries, prefix);
                }
                if jimg
                    .image
                    .has_resource(&format!("/packages/{}", prefix.replace('/', ".")))
                {
                    return true;
                }
                jimg.ensure_indexed();
            }
            if jimg.package_prefixes.read().contains(prefix) {
                return true;
            }
        }
        sources_have_package_prefix(&self.user_entries, prefix)
    }

    /// Return `true` if `package_internal` (e.g., `"java/lang"`) exists in the classpath/JDK.
    #[must_use]
    pub fn has_package(&self, package_internal: &str) -> bool {
        if package_internal == "java/lang" {
            return true;
        }
        if sources_have_package(&self.boot_entries, package_internal) {
            return true;
        }
        if let Some(ct) = &self.ct_sym {
            if ct.packages.contains_key(package_internal) {
                return true;
            }
        } else if let Some(jimg) = &self.jimage
            && !package_internal.is_empty()
        {
            if jimg.indexed.load(Ordering::Acquire) {
                if jimg.packages.read().contains_key(package_internal) {
                    return true;
                }
            } else if jimg.has_packages_tree {
                if jimg.lookup_package_modules(package_internal).is_some() {
                    return true;
                }
            } else if jimg
                .image
                .has_resource(&format!("/packages/{}", package_internal.replace('/', ".")))
            {
                return true;
            }
        }
        sources_have_package(&self.user_entries, package_internal)
    }

    /// Search binary classes on the boot/JDK and user classpath whose simple name matches `query`.
    ///
    /// When `exact` is `true`, performs a case-sensitive exact simple-name match (useful for
    /// auto-import quick fixes); otherwise performs a case-insensitive prefix match (useful for
    /// type completions). Synthetic and anonymous `$` classes are excluded, and standard `java.*`
    /// / `javax.*` classes are ranked ahead of internal JDK packages.
    #[must_use]
    pub fn search_classes_by_simple_name(
        &self,
        query: &str,
        exact: bool,
        limit: usize,
    ) -> Vec<String> {
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let query_lower = if exact {
            String::new()
        } else {
            query.to_ascii_lowercase()
        };
        let mut matched = BTreeSet::new();

        let matches_name = |internal: &str| -> bool {
            let simple = internal.rsplit('/').next().unwrap_or(internal);
            if simple.is_empty()
                || simple.contains('$')
                || simple == "package-info"
                || simple == "module-info"
            {
                return false;
            }
            if exact {
                simple == query
            } else {
                simple.len() >= query_lower.len()
                    && simple
                        .get(..query_lower.len())
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&query_lower))
            }
        };

        let scan_sources = |sources: &[ClassPathSource], out: &mut BTreeSet<String>| {
            for source in sources {
                match source {
                    ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                        for internal in jar.entries.keys() {
                            if matches_name(internal) {
                                out.insert(internal.clone());
                            }
                        }
                    }
                    ClassPathSource::Directory(dir) => {
                        for internal in dir.all_classes().iter() {
                            if matches_name(internal) {
                                out.insert(internal.clone());
                            }
                        }
                    }
                }
            }
        };

        scan_sources(&self.boot_entries, &mut matched);
        if let Some(ct) = &self.ct_sym {
            for internal in ct.entries.keys() {
                if matches_name(internal) {
                    matched.insert(internal.clone());
                }
            }
        } else if let Some(jimg) = &self.jimage {
            jimg.ensure_indexed();
            for internal in jimg.classes.read().keys() {
                if matches_name(internal) {
                    matched.insert(internal.clone());
                }
            }
        }
        scan_sources(&self.user_entries, &mut matched);

        if self.observable.is_some() {
            matched.retain(|item| self.has_class(item));
        }

        let mut ranked: Vec<String> = matched.into_iter().collect();
        ranked.sort_by(|a, b| {
            let rank = |name: &str| -> u8 {
                if name.starts_with("java/lang/") {
                    0
                } else if name.starts_with("java/util/") {
                    1
                } else if name.starts_with("java/") {
                    2
                } else if name.starts_with("javax/") {
                    3
                } else if name.starts_with("com/sun/")
                    || name.starts_with("sun/")
                    || name.starts_with("jdk/internal/")
                {
                    5
                } else {
                    4
                }
            };
            rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
        });
        ranked.truncate(limit);
        ranked
    }

    /// List direct child package segments beneath `prefix_internal` (e.g. `"java"` -> `["io", "lang", ...]`).
    #[must_use]
    pub fn list_subpackages(&self, prefix_internal: &str) -> Vec<String> {
        let mut children = BTreeSet::new();
        let collect_prefix_set = |prefixes: &AHashSet<String>, out: &mut BTreeSet<String>| {
            for pkg in prefixes {
                if pkg.is_empty() {
                    continue;
                }
                if prefix_internal.is_empty() {
                    let first = pkg.split('/').next().unwrap_or("");
                    if !first.is_empty() {
                        out.insert(first.to_string());
                    }
                } else if let Some(rest) = pkg
                    .strip_prefix(prefix_internal)
                    .and_then(|s| s.strip_prefix('/'))
                {
                    let seg = rest.split('/').next().unwrap_or("");
                    if !seg.is_empty() {
                        out.insert(seg.to_string());
                    }
                }
            }
        };

        let scan_sources = |sources: &[ClassPathSource], out: &mut BTreeSet<String>| {
            for source in sources {
                match source {
                    ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                        collect_prefix_set(&jar.package_prefixes, out);
                    }
                    ClassPathSource::Directory(dir) => {
                        let listing = if prefix_internal.is_empty() {
                            dir.root_listing()
                        } else {
                            dir.nested_listing(prefix_internal)
                        };
                        if let Some(listing) = listing {
                            for sub in &listing.subdirs {
                                out.insert(sub.clone());
                            }
                        }
                    }
                }
            }
        };

        scan_sources(&self.boot_entries, &mut children);
        if let Some(ct) = &self.ct_sym {
            collect_prefix_set(&ct.package_prefixes, &mut children);
        } else if let Some(jimg) = &self.jimage {
            jimg.ensure_indexed();
            collect_prefix_set(&jimg.package_prefixes.read(), &mut children);
        }
        scan_sources(&self.user_entries, &mut children);
        children.into_iter().collect()
    }
}

fn is_valid_java_package_segment(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_' || first == '$')
        && chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
}

fn collect_dir_classes(root: &Path, max_dirs: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), String::new()));
    let mut dirs_visited = 0usize;
    while let Some((dir, pkg_prefix)) = queue.pop_front() {
        if dirs_visited >= max_dirs {
            break;
        }
        dirs_visited += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let is_dir = if ft.is_symlink() {
                entry.path().is_dir()
            } else {
                ft.is_dir()
            };
            if is_dir {
                if !is_valid_java_package_segment(&name) {
                    continue;
                }
                let next_prefix = if pkg_prefix.is_empty() {
                    name
                } else {
                    format!("{pkg_prefix}/{name}")
                };
                queue.push_back((entry.path(), next_prefix));
            } else if let Some(stem) = name.strip_suffix(".class") {
                if stem.is_empty()
                    || stem.contains('$')
                    || stem == "package-info"
                    || stem == "module-info"
                {
                    continue;
                }
                let is_readable_file = if ft.is_symlink() {
                    entry.path().is_file()
                } else {
                    !ft.is_dir()
                };
                if is_readable_file {
                    let internal = if pkg_prefix.is_empty() {
                        stem.to_string()
                    } else {
                        format!("{pkg_prefix}/{stem}")
                    };
                    out.push(internal);
                }
            }
        }
    }
    out
}

struct UserClassPathEntries {
    entries: Vec<ClassPathSource>,
    modules: AHashMap<String, Option<Arc<BinaryModuleInfo>>>,
    duplicate_module: Option<String>,
    source_roots: Vec<PathBuf>,
}

// Expand only ordinary class-path archives, depth first, immediately after their
// referring archive. The visited set is shared across all explicit entries.
fn push_user_path(
    path: &Path,
    out: &mut Vec<ClassPathSource>,
    source_roots: &mut Vec<PathBuf>,
    target: u16,
    visited: &mut AHashSet<PathBuf>,
) -> Result<()> {
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        if !visited.insert(crate::sourcepath::normalized_path(&path)) {
            continue;
        }
        source_roots.push(path.clone());
        let before = out.len();
        push_path_source(&path, out, target)?;
        if let Some(ClassPathSource::Jar(jar)) = out.get(before)
            && !jar.manifest_class_path.is_empty()
        {
            #[cfg(any(unix, windows, target_os = "wasi"))]
            if let Ok(base) = url::Url::from_file_path(std::path::absolute(&path)?) {
                pending.extend(
                    jar.manifest_class_path
                        .split_ascii_whitespace()
                        .rev()
                        .filter_map(|entry| base.join(entry).ok()?.to_file_path().ok()),
                );
                continue;
            }
            // Targets without file URL conversions can still resolve relative paths.
            if let Some(parent) = path.parent() {
                pending.extend(
                    jar.manifest_class_path
                        .split_ascii_whitespace()
                        .rev()
                        .filter(|entry| !entry.contains(':'))
                        .map(|entry| parent.join(entry)),
                );
            }
        }
    }
    Ok(())
}

fn class_path_entries(
    options: &CompilerOptions,
    source_roots: &mut Vec<PathBuf>,
) -> Result<Vec<ClassPathSource>> {
    let mut user_entries = Vec::new();
    let mut visited = AHashSet::new();
    let target = options.archive_target();
    if options.class_path.is_empty() && options.use_default_class_path {
        user_entries.push(ClassPathSource::Directory(Arc::new(
            DirectoryClassProvider::new_default_cwd(PathBuf::from(".")),
        )));
    } else {
        for p in &options.class_path {
            if p.file_name().is_some_and(|name| name == "*") {
                let dir = p
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    let mut jars: Vec<_> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|path| {
                            path.extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
                                && path.is_file()
                        })
                        .collect();
                    jars.sort();
                    for jar in jars {
                        push_user_path(
                            &jar,
                            &mut user_entries,
                            source_roots,
                            target,
                            &mut visited,
                        )?;
                    }
                }
            } else if options.output_dir.as_ref() == Some(p) && !p.exists() {
                // The first compile on this index can create the class-path root.
                if visited.insert(crate::sourcepath::normalized_path(p)) {
                    source_roots.push(p.clone());
                    user_entries.push(ClassPathSource::Directory(Arc::new(
                        DirectoryClassProvider::new(p.clone()),
                    )));
                }
            } else {
                push_user_path(p, &mut user_entries, source_roots, target, &mut visited)?;
            }
        }
    }

    Ok(user_entries)
}

impl CompilerOptions {
    // The public index constructors also accept options before apply_release.
    pub(crate) fn archive_target(&self) -> u16 {
        self.release
            .map_or_else(|| self.target_version.feature(), SourceVersion::feature)
    }

    /// JDKs before 23 discover processors implicitly. Since JDK 14 a Plugin service
    /// can also opt into automatic startup, independently of -proc:none and --release.
    /// Only the JVM can evaluate a provider's `autoStart()` method.
    #[must_use]
    pub fn requires_jvm_for_jdk(&self, jdk: SourceVersion) -> bool {
        self.requires_jvm_with_index(jdk, None)
    }

    /// Check for Java services using an existing index for these options, avoiding
    /// a second pass over the class path and its transitive manifest entries.
    #[must_use]
    pub fn requires_jvm_with_index(
        &self,
        jdk: SourceVersion,
        index: Option<&ClassPathIndex>,
    ) -> bool {
        const PROCESSOR: &str = "META-INF/services/javax.annotation.processing.Processor";
        const PLUGIN: &str = "META-INF/services/com.sun.source.util.Plugin";
        if self.enable_preview || self.requires_jvm_plugins_or_processors() {
            return true;
        }
        let processors = jdk.feature() < 23 && self.proc_mode == crate::options::ProcMode::Default;
        let plugins = jdk.feature() >= 14;
        if !plugins && !processors {
            return false;
        }
        let registered = |entry: &ClassPathSource| {
            let has = |service: &str| match entry {
                ClassPathSource::Directory(dir) => dir.root.join(service).is_file(),
                ClassPathSource::Jar(jar) => jar.archive.lock().index_for_name(service).is_some(),
                ClassPathSource::Jmod(_) => false,
            };
            (plugins && has(PLUGIN)) || (processors && has(PROCESSOR))
        };
        // Even with processing disabled javac loads plugins from the configured
        // processor loader instead of the application class path.
        if !self.processor_module_path.is_empty() {
            let paths = Self {
                module_path: self.processor_module_path.clone(),
                use_default_class_path: false,
                ..Self::default()
            };
            return build_user_entries(&paths).is_ok_and(|entries| {
                entries.modules.values().flatten().any(|module| {
                    module
                        .provides
                        .iter()
                        .any(|(name, _)| name == "com/sun/source/util/Plugin")
                }) || entries.entries.iter().any(registered)
            });
        }
        if !self.processor_path.is_empty() {
            let paths = Self {
                class_path: self.processor_path.clone(),
                ..Self::default()
            };
            return class_path_entries(&paths, &mut Vec::new())
                .is_ok_and(|entries| entries.iter().any(registered));
        }
        if let Some(index) = index {
            return index
                .user_entries
                .iter()
                .filter(|entry| entry.module_name().is_none())
                .any(registered);
        }
        class_path_entries(self, &mut Vec::new())
            .is_ok_and(|entries| entries.iter().any(registered))
    }
}

fn read_exploded_module(path: &Path) -> Result<BinaryModuleInfo> {
    let bytes = std::fs::read(path)?;
    BinaryClassInfo::parse(&bytes, None)
        .and_then(|info| info.module)
        .ok_or_else(|| {
            Error::InvalidOption(format!("invalid module descriptor: {}", path.display()))
        })
}

fn build_user_entries(options: &CompilerOptions) -> Result<UserClassPathEntries> {
    options.validate_module_paths()?;
    if !options.module_source_path.is_empty()
        && let Some(dir) = &options.output_dir
        && dir.join("module-info.class").is_file()
    {
        return Err(Error::InvalidOption(format!(
            "in multi-module mode, the output directory cannot be an exploded module: {}",
            dir.display()
        )));
    }
    let mut source_roots = Vec::new();
    let mut user_entries = class_path_entries(options, &mut source_roots)?;
    let mut duplicate_module = None;
    let mut module_path_modules: AHashMap<String, Option<Arc<BinaryModuleInfo>>> = AHashMap::new();
    // A single module's output is added after entering the source descriptor.
    let previous = options.output_dir.iter().filter(|dir| {
        !options.module_source_path.is_empty() && dir.is_dir() && !options.module_path.contains(dir)
    });
    let target = options.archive_target();
    for p in previous.chain(&options.module_path) {
        let mut path_modules = AHashMap::new();
        let mut path_entries = Vec::new();
        if p.is_dir() {
            let mut directory = DirectoryClassProvider::new(p.clone());
            let direct_mod = p.join("module-info.class");
            if direct_mod.is_file() {
                let mi = read_exploded_module(&direct_mod)?;
                if module_path_modules.contains_key(&mi.name) {
                    continue;
                }
                directory.module_name = Some(mi.name.clone());
                module_path_modules.insert(mi.name.clone(), Some(Arc::new(mi)));
                user_entries.push(ClassPathSource::Directory(Arc::new(directory)));
                continue;
            }
            // A container of modules is not itself an unnamed class path directory.
            if let Ok(read_dir) = std::fs::read_dir(p) {
                let mut children: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
                children.sort();
                for child in children {
                    if child.is_dir() {
                        let child_mod = child.join("module-info.class");
                        if child_mod.is_file() {
                            let mi = read_exploded_module(&child_mod)?;
                            let module_name = mi.name.clone();
                            path_modules.insert(mi.name.clone(), Some(Arc::new(mi)));
                            path_entries.push(ClassPathSource::Directory(Arc::new(
                                DirectoryClassProvider {
                                    module_name: Some(module_name),
                                    ..DirectoryClassProvider::new(child)
                                },
                            )));
                        }
                    } else if child.is_file()
                        && child.extension().is_some_and(|e| {
                            e.eq_ignore_ascii_case("jar")
                                || e.eq_ignore_ascii_case("jmod")
                                || e.eq_ignore_ascii_case("zip")
                        })
                    {
                        push_module_archive_source(
                            target,
                            &child,
                            &mut path_entries,
                            &mut path_modules,
                        )?;
                    }
                }
            }
            let mut seen = AHashSet::new();
            for name in path_entries.iter().filter_map(ClassPathSource::module_name) {
                if !seen.insert(name) {
                    duplicate_module.get_or_insert_with(|| name.to_owned());
                    break;
                }
            }
        } else {
            push_module_archive_source(target, p, &mut path_entries, &mut path_modules)?;
        }
        // Duplicates within one directory are errors. Across path entries the
        // first definition wins as a whole (classes and descriptor together).
        user_entries.extend(path_entries.into_iter().filter(|entry| {
            entry
                .module_name()
                .is_none_or(|name| !module_path_modules.contains_key(name))
        }));
        for (name, info) in path_modules {
            module_path_modules.entry(name).or_insert(info);
        }
    }

    Ok(UserClassPathEntries {
        entries: user_entries,
        modules: module_path_modules,
        duplicate_module,
        source_roots,
    })
}

fn sources_have_class(sources: &[ClassPathSource], internal_name: &str) -> bool {
    sources.iter().any(|src| src.has_class(internal_name))
}

fn load_from_sources_with<T>(
    sources: &[ClassPathSource],
    internal_name: &str,
    parse: fn(&[u8], Option<String>) -> Option<T>,
) -> LoadOutcome<T> {
    // The first matching entry owns the name even if it fails to read or parse.
    let Some(src) = sources.iter().find(|src| src.has_class(internal_name)) else {
        return LoadOutcome::NotFound;
    };
    match src.load_with(internal_name, parse) {
        Some(val) => LoadOutcome::Loaded(val),
        None => LoadOutcome::Invalid,
    }
}

impl ClassPathSource {
    fn load_with<T>(&self, name: &str, parse: fn(&[u8], Option<String>) -> Option<T>) -> Option<T> {
        match self {
            Self::Directory(dir) => dir.load_with(name, parse),
            Self::Jar(jar) | Self::Jmod(jar) => jar.load_with(name, parse),
        }
    }
}

fn collect_package_classes_from_sources(
    sources: &[ClassPathSource],
    package_internal: &str,
    results: &mut BTreeSet<String>,
) {
    for src in sources {
        match src {
            ClassPathSource::Directory(dir) => {
                dir.collect_package_classes(package_internal, results);
            }
            ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                if let Some(list) = jar.packages.get(package_internal) {
                    results.extend(list.iter().cloned());
                }
            }
        }
    }
}

fn sources_have_package_prefix(sources: &[ClassPathSource], prefix: &str) -> bool {
    for src in sources {
        match src {
            ClassPathSource::Directory(dir) => {
                if dir.has_dir(prefix) {
                    return true;
                }
            }
            ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                if jar.package_prefixes.contains(prefix) {
                    return true;
                }
            }
        }
    }
    false
}

fn sources_have_package(sources: &[ClassPathSource], package_internal: &str) -> bool {
    for src in sources {
        match src {
            ClassPathSource::Directory(dir) => {
                if dir.has_dir(package_internal) {
                    return true;
                }
            }
            ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                if jar.packages.contains_key(package_internal) {
                    return true;
                }
            }
        }
    }
    false
}

fn insert_package_prefixes(set: &mut AHashSet<String>, pkg: &str) {
    if pkg.is_empty() || !set.insert(pkg.to_string()) {
        return;
    }
    let mut slice = pkg;
    while let Some((prefix, _)) = slice.rsplit_once('/') {
        if !set.insert(prefix.to_string()) {
            break;
        }
        slice = prefix;
    }
}

fn automatic_module_name(stem: &str) -> String {
    // Preserve the full name for legacy numeric stems such as 123-456.
    if stem.starts_with(|c: char| c.is_ascii_digit()) {
        return stem.replace('-', ".");
    }

    // The first dash followed by a version starts the suffix. Every run
    // of non-alphanumeric characters in the remaining stem separates words.
    let base = stem
        .match_indices('-')
        .find_map(|(i, _)| {
            let suffix = stem.get(i + 1..)?;
            let rest = suffix.trim_start_matches(|c: char| c.is_ascii_digit());
            if rest.len() < suffix.len() && (rest.is_empty() || rest.starts_with('.')) {
                stem.get(..i)
            } else {
                None
            }
        })
        .unwrap_or(stem);
    base.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn valid_module_name(name: &str) -> bool {
    name.split('.').all(|part| {
        let stream = crate::lexer::lex(
            crate::FileId::SYNTHETIC,
            part,
            SourceVersion::Java25,
            &mut crate::diagnostic::DiagnosticBag::new(),
        );
        stream
            .tokens
            .first()
            .is_some_and(|token| token.kind == crate::lexer::TokenKind::Ident)
            && stream.text_at(0, part) == part
    })
}

fn push_module_archive_source(
    target: u16,
    path: &Path,
    out: &mut Vec<ClassPathSource>,
    modules: &mut AHashMap<String, Option<Arc<BinaryModuleInfo>>>,
) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jmod"))
    {
        let provider = Arc::new(ZipClassProvider::open_jmod(path)?);
        if let Some(ci) = provider.load_with("module-info", BinaryClassInfo::parse)
            && let Some(mi) = ci.module
        {
            modules.insert(mi.name.clone(), Some(Arc::new(mi)));
        } else if let Some(name) = provider.module_name.clone() {
            modules.entry(name).or_insert(None);
        }
        out.push(ClassPathSource::Jmod(provider));
    } else if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip"))
    {
        let mut provider = ZipClassProvider::open_jar(path, target)?;
        if let Some(ci) = provider.load_with("module-info", BinaryClassInfo::parse)
            && let Some(mi) = ci.module
        {
            provider.module_name = Some(mi.name.clone());
            modules.insert(mi.name.clone(), Some(Arc::new(mi)));
        } else if provider.entries.contains_key("module-info") {
            return Err(Error::InvalidOption(format!(
                "invalid module-info.class in {}",
                path.display()
            )));
        } else if let Some(name) = provider.automatic_module_name.take() {
            if !valid_module_name(&name) {
                return Err(Error::InvalidOption(format!(
                    "invalid automatic module name {name} in {}",
                    path.display()
                )));
            }
            provider.module_name = Some(name.clone());
            modules.entry(name).or_insert(None);
        } else if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let auto_name = automatic_module_name(stem);
            if !auto_name.is_empty() {
                provider.module_name = Some(auto_name.clone());
                modules.entry(auto_name).or_insert(None);
            }
        }
        out.push(ClassPathSource::Jar(Arc::new(provider)));
    } else if path.is_dir() {
        out.push(ClassPathSource::Directory(Arc::new(
            DirectoryClassProvider::new(path.to_path_buf()),
        )));
    }
    Ok(())
}

fn is_java_base_exclusive_package(pkg: &str) -> bool {
    matches!(
        pkg,
        "java/lang"
            | "java/lang/annotation"
            | "java/lang/invoke"
            | "java/lang/ref"
            | "java/lang/reflect"
            | "java/io"
            | "java/math"
            | "java/net"
            | "java/nio"
            | "java/nio/channels"
            | "java/nio/charset"
            | "java/nio/file"
            | "java/security"
            | "java/text"
            | "java/time"
            | "java/util"
            | "java/util/concurrent"
            | "java/util/function"
            | "java/util/regex"
            | "java/util/stream"
    )
}

fn load_patches(
    options: &CompilerOptions,
    entries: &mut Vec<ClassPathSource>,
) -> Result<Vec<(PathBuf, String)>> {
    let mut roots = Vec::new();
    for (module, paths) in &options.patch_modules {
        for path in paths {
            roots.push((path.clone(), module.clone()));
            let start = entries.len();
            push_path_source(path, entries, options.archive_target())?;
            for src in entries.iter_mut().skip(start) {
                let name = match src {
                    ClassPathSource::Directory(dir) => {
                        Arc::get_mut(dir).map(|d| &mut d.module_name)
                    }
                    ClassPathSource::Jar(jar) | ClassPathSource::Jmod(jar) => {
                        Arc::get_mut(jar).map(|j| &mut j.module_name)
                    }
                }
                .ok_or_else(|| Error::Internal("shared module patch entry".into()))?;
                *name = Some(module.clone());
            }
        }
    }
    Ok(roots)
}

fn push_path_source(path: &Path, out: &mut Vec<ClassPathSource>, target: u16) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        out.push(ClassPathSource::Directory(Arc::new(
            DirectoryClassProvider::new(path.to_path_buf()),
        )));
    } else if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jmod"))
    {
        out.push(ClassPathSource::Jmod(Arc::new(
            ZipClassProvider::open_jmod(path)?,
        )));
    } else if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip"))
    {
        out.push(ClassPathSource::Jar(Arc::new(ZipClassProvider::open_jar(
            path, target,
        )?)));
    }
    Ok(())
}

/// Auto-discover a local JDK installation (`JAVA_HOME`, `~/.ristretto/<platform>/*`, or `/jdk` on WASI).
#[must_use]
pub fn discover_default_java_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        let p = PathBuf::from(home);
        if is_valid_jdk_home(&p) {
            return Some(p);
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let p = PathBuf::from("/jdk");
        if is_valid_jdk_home(&p) {
            return Some(p);
        }
    }
    if let Some(home_dir) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let platform = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some("macos-aarch64")
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Some("macos-x64")
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some("linux-x64")
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Some("linux-aarch64")
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            Some("windows-x64")
        } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
            Some("windows-aarch64")
        } else {
            None
        };
        if let Some(plat) = platform {
            let dir = PathBuf::from(home_dir).join(".ristretto").join(plat);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                let mut candidates: Vec<(u32, PathBuf)> = Vec::new();
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let major: u32 = name
                        .split(['.', '+', '-', '_'])
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let path = if cfg!(target_os = "macos")
                        && entry.path().join("Contents/Home").is_dir()
                    {
                        entry.path().join("Contents/Home")
                    } else {
                        entry.path()
                    };
                    if is_valid_jdk_home(&path) {
                        candidates.push((major, path));
                    }
                }
                candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
                if let Some((_, best)) = candidates.into_iter().next() {
                    return Some(best);
                }
            }
        }
    }
    None
}

fn is_valid_jdk_home(path: &Path) -> bool {
    path.join("lib").join("modules").is_file()
        || path.join("jre").join("lib").join("rt.jar").is_file()
        || path.join("lib").join("rt.jar").is_file()
}

fn detect_host_jdk_major(home: &Path) -> Option<u16> {
    if let Ok(release) = std::fs::read_to_string(home.join("release")) {
        for line in release.lines() {
            if let Some(val) = line.strip_prefix("JAVA_VERSION=") {
                let cleaned = val.trim().trim_matches('"');
                if let Some(major) = parse_jdk_major_version(cleaned) {
                    return Some(major);
                }
            }
        }
    }
    if let Ok(vtxt) = std::fs::read_to_string(home.join("version.txt"))
        && let Some(major) = parse_jdk_major_version(vtxt.trim())
    {
        return Some(major);
    }
    if home.join("jre").join("lib").join("rt.jar").is_file() {
        return Some(8);
    }
    None
}

fn parse_jdk_major_version(version: &str) -> Option<u16> {
    let mut parts = version.split(['.', 'u', '-', '_', '+']);
    let first: u16 = parts.next()?.parse().ok()?;
    if first == 1 {
        parts.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// Check whether `jimg.image` contains `/{module}/{internal_name}.class` using a stack buffer
/// (zero heap allocation for normal class names, zero resource decompression).
fn jimage_has_class_in_module(image: &Image, module: &str, internal_name: &str) -> bool {
    let needed = 1 + module.len() + 1 + internal_name.len() + 6;
    if needed <= 256 {
        let mut buf = [0u8; 256];
        let mut cursor = Cursor::new(&mut buf[..]);
        let ok = std::io::Write::write_all(&mut cursor, b"/").is_ok()
            && std::io::Write::write_all(&mut cursor, module.as_bytes()).is_ok()
            && std::io::Write::write_all(&mut cursor, b"/").is_ok()
            && std::io::Write::write_all(&mut cursor, internal_name.as_bytes()).is_ok()
            && std::io::Write::write_all(&mut cursor, b".class").is_ok();
        if ok
            && let Some(slice) = buf.get(..needed)
            && let Ok(path) = std::str::from_utf8(slice)
        {
            return image.has_resource(path);
        }
    }
    image.has_resource(&format!("/{module}/{internal_name}.class"))
}

fn jimage_has_class(jimg: &JImageState, internal_name: &str, pkg: &str) -> bool {
    if jimg.indexed.load(Ordering::Acquire) {
        return jimg.classes.read().contains_key(internal_name);
    }
    if jimage_has_class_in_module(&jimg.image, "java.base", internal_name) {
        return true;
    }
    if is_java_base_exclusive_package(pkg) {
        return false;
    }
    if jimg.has_packages_tree {
        let Some(mods) = jimg.lookup_package_modules(pkg) else {
            return false;
        };
        return mods.iter().any(|(mod_name, is_empty)| {
            !is_empty
                && mod_name != "java.base"
                && jimage_has_class_in_module(&jimg.image, mod_name, internal_name)
        });
    }
    let dotted = pkg.replace('/', ".");
    if jimg.image.has_resource(&format!("/packages/{dotted}")) {
        jimg.ensure_indexed();
        return jimg.classes.read().contains_key(internal_name);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_object_from_jimage_and_ct_sym() {
        let Some(home) = discover_default_java_home() else {
            return;
        };
        let opts = CompilerOptions {
            java_home: Some(home.clone()),
            ..CompilerOptions::default()
        };
        let index = ClassPathIndex::from_options(&opts).expect("index");
        let obj = index.load_class("java/lang/Object").expect("Object");
        assert_eq!(obj.internal_name, "java/lang/Object");
        assert!(obj.super_name.is_none());
        assert!(obj.methods.iter().any(|m| m.name == "toString"));

        let str_cls = index.load_class("java/lang/String").expect("String");
        assert_eq!(str_cls.super_name.as_deref(), Some("java/lang/Object"));
        assert!(
            str_cls
                .interfaces
                .iter()
                .any(|i| i == "java/lang/CharSequence")
        );

        // Verify ct.sym `--release 11`
        let opts11 = CompilerOptions {
            java_home: Some(home),
            release: Some(SourceVersion::Java11),
            ..CompilerOptions::default()
        };
        let index11 = ClassPathIndex::from_options(&opts11).expect("index11");
        let obj11 = index11
            .load_class("java/lang/Object")
            .expect("Object in Java 11");
        assert_eq!(obj11.internal_name, "java/lang/Object");
        // `java/lang/Record` was introduced in Java 16 — must NOT exist in `--release 11`!
        assert!(index11.load_class("java/lang/Record").is_none());

        // Exercise ct.sym module, package, prefix, and listing queries.
        assert!(index11.has_module("java.base"));
        assert!(!index11.has_module("not.a.real.module"));
        assert!(index11.has_package("java/util"));
        assert!(!index11.has_package("no/such/pkg"));
        assert!(index11.has_package_prefix("java/util"));
        assert!(!index11.has_package_prefix(""));
        assert!(index11.first_package_class("java/util").is_some());
        assert_ne!(index11.list_package_classes("java/util").len(), 0);
        assert!(matches!(
            index11.module_of_class("no/such/Class"),
            ClassModule::NotFound
        ));
    }

    #[test]
    fn test_jimage_and_ct_sym_module_limits_and_add_modules() {
        let Some(home) = discover_default_java_home() else {
            return;
        };
        let index = ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(home.clone()),
            ..CompilerOptions::default()
        })
        .expect("index");
        let index11 = ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(home.clone()),
            release: Some(SourceVersion::Java11),
            ..CompilerOptions::default()
        })
        .expect("index11");

        // Exercise JImage indexed paths & `--limit-modules` observable filtering.
        let limited = index
            .with_user_classpath(&CompilerOptions {
                java_home: Some(home.clone()),
                limit_modules: vec!["java.base".to_string()],
                add_modules: vec!["ALL-DEFAULT".to_string(), "ALL-MODULE-PATH".to_string()],
                ..CompilerOptions::default()
            })
            .expect("limited index");
        assert!(limited.has_module("java.base"));
        assert!(!limited.has_module("java.sql"));
        assert!(limited.load_module_info("java.sql").is_none());
        assert!(matches!(
            limited.module_of_class("java/sql/Driver"),
            ClassModule::NotFound
        ));
        assert_ne!(limited.list_package_classes("java/util").len(), 0);
        assert!(limited.has_package("java/util"));
        assert!(limited.has_package_prefix("java/util"));
        assert!(limited.has_package_prefix("org"));
        assert!(!limited.has_package_prefix("not_a_pkg"));

        let all_sys = index
            .with_user_classpath(&CompilerOptions {
                java_home: Some(home.clone()),
                add_modules: vec!["ALL-SYSTEM".to_string()],
                ..CompilerOptions::default()
            })
            .expect("all system index");
        assert!(all_sys.has_module("java.base"));
        // Also exercise `ALL-SYSTEM` on `ct.sym` (`--release 11`).
        let ct_sys = index11
            .with_user_classpath(&CompilerOptions {
                java_home: Some(home.clone()),
                release: Some(SourceVersion::Java11),
                limit_modules: vec!["java.base".to_string()],
                ..CompilerOptions::default()
            })
            .expect("ct limited");
        assert!(matches!(
            ct_sys.module_of_class("java/sql/Driver"),
            ClassModule::NotFound
        ));
        let _ = index11
            .with_user_classpath(&CompilerOptions {
                java_home: Some(home.clone()),
                release: Some(SourceVersion::Java11),
                add_modules: vec!["ALL-SYSTEM".to_string()],
                ..CompilerOptions::default()
            })
            .expect("ct all-system");
        // Missing module in `--add-modules` and `--limit-modules` return InvalidOption errors.
        assert!(
            limited
                .with_user_classpath(&CompilerOptions {
                    java_home: Some(home.clone()),
                    add_modules: vec!["no.such.module.xyz".to_string()],
                    ..CompilerOptions::default()
                })
                .is_err()
        );
        assert!(
            limited
                .with_user_classpath(&CompilerOptions {
                    java_home: Some(home),
                    limit_modules: vec!["no.such.module.xyz".to_string()],
                    ..CompilerOptions::default()
                })
                .is_err()
        );
    }

    fn write_zip_entries(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = File::create(path).expect("create zip");
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, opts).expect("start file");
            writer.write_all(bytes).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }

    fn minimal_class_bytes(internal_name: &str) -> Vec<u8> {
        let mut cf = ristretto_classfile::ClassFile::default();
        let this_idx = cf.constant_pool.add_class(internal_name).expect("this");
        let super_idx = cf
            .constant_pool
            .add_class("java/lang/Object")
            .expect("super");
        cf.this_class = this_idx;
        cf.super_class = super_idx;
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes).expect("encode class");
        bytes
    }

    #[test]
    fn test_directory_provider_nested_and_symlink_edge_cases() {
        let dir = ristretto_test_util::new_tempdir().expect("tempdir");
        let root = dir.path();

        let classes_dir = root.join("classes");
        std::fs::create_dir_all(classes_dir.join("a/b/c")).expect("mkdirs");
        let root_cls = minimal_class_bytes("RootCls");
        let nested_cls = minimal_class_bytes("a/b/c/Leaf");
        std::fs::write(classes_dir.join("RootCls.class"), &root_cls).expect("write RootCls");
        std::fs::write(classes_dir.join("a/b/c/Leaf.class"), &nested_cls).expect("write Leaf");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                classes_dir.join("a/b/c/Leaf.class"),
                classes_dir.join("LinkedLeaf.class"),
            )
            .expect("symlink file");
            std::os::unix::fs::symlink(classes_dir.join("a/b/c"), classes_dir.join("linked_dir"))
                .expect("symlink dir");
        }

        let dir_provider = DirectoryClassProvider::new(classes_dir);
        assert!(dir_provider.has_dir(""));
        assert!(dir_provider.has_dir("a"));
        assert!(dir_provider.has_dir("a/b"));
        assert!(dir_provider.has_dir("a/b/c"));
        assert!(dir_provider.has_dir("a/b/c"));
        assert!(!dir_provider.has_dir("missing/sub/dir"));
        let mut root_classes = BTreeSet::new();
        dir_provider.collect_package_classes("", &mut root_classes);
        assert!(root_classes.contains("RootCls"));
        let missing_provider = DirectoryClassProvider::new(root.join("does_not_exist"));
        assert!(!missing_provider.has_dir("a"));
        assert!(!missing_provider.has_dir(""));
    }

    #[test]
    fn test_jar_jmod_and_module_path_edge_cases() {
        let dir = ristretto_test_util::new_tempdir().expect("tempdir");
        let root = dir.path();
        let classes_dir = root.join("classes");
        std::fs::create_dir_all(classes_dir.join("a/b/c")).expect("mkdirs");
        std::fs::write(
            classes_dir.join("a/b/c/Leaf.class"),
            minimal_class_bytes("a/b/c/Leaf"),
        )
        .expect("write Leaf");

        // Multi-release JAR with malformed META-INF/versions entries, plus numeric automatic module JAR, plus JMOD.
        let mr_jar = root.join("123-456.jar");
        let mr_cls = minimal_class_bytes("pkg/MrClass");
        write_zip_entries(
            &mr_jar,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n",
                ),
                ("META-INF/versions/no_slash.class", &mr_cls),
                ("META-INF/versions/notnum/pkg/MrClass.class", &mr_cls),
                ("pkg/MrClass.class", &mr_cls),
            ],
        );

        let jmod_path = root.join("demo.jmod");
        let jmod_cls = minimal_class_bytes("jmodpkg/ModClass");
        write_zip_entries(&jmod_path, &[("classes/jmodpkg/ModClass.class", &jmod_cls)]);

        let auto_jar = root.join("auto-lib-1.2.jar");
        let auto_cls = minimal_class_bytes("autopkg/Auto");
        write_zip_entries(&auto_jar, &[("autopkg/Auto.class", &auto_cls)]);

        let mut sources = Vec::new();
        let mut mods = AHashMap::new();
        push_module_archive_source(25, &root.join("missing.jar"), &mut sources, &mut mods)
            .expect("missing");
        push_module_archive_source(25, &jmod_path, &mut sources, &mut mods).expect("jmod");
        push_module_archive_source(25, &mr_jar, &mut sources, &mut mods).expect("mr jar");
        push_module_archive_source(25, &classes_dir, &mut sources, &mut mods).expect("dir");
        assert!(mods.contains_key("123.456"));

        let mut patch_modules = std::collections::BTreeMap::new();
        patch_modules.insert("java.base".to_string(), vec![mr_jar.clone()]);
        let opts = CompilerOptions {
            no_system: true,
            boot_class_path: vec![classes_dir],
            class_path: vec![mr_jar.clone(), jmod_path.clone(), root.join("absent.jar")],
            module_path: vec![auto_jar, jmod_path],
            add_modules: vec!["ALL-MODULE-PATH".to_string(), "ALL-SYSTEM".to_string()],
            patch_modules,
            add_exports: vec![
                crate::options::AddExport {
                    source_module: "java.base".to_string(),
                    package: "pkg".to_string(),
                    target_module: "m.one".to_string(),
                },
                crate::options::AddExport {
                    source_module: "java.base".to_string(),
                    package: "pkg".to_string(),
                    target_module: "m.two".to_string(),
                },
                crate::options::AddExport {
                    source_module: "java.base".to_string(),
                    package: "pkg".to_string(),
                    target_module: "ALL-UNNAMED".to_string(),
                },
            ],
            ..CompilerOptions::default()
        };
        assert!(!opts.requires_jvm_for_jdk(SourceVersion::Java17));

        let idx = ClassPathIndex::from_options(&opts).expect("no_system index");
        assert!(idx.has_module("java.base"));
        assert!(!idx.has_module("other.mod"));
        assert!(idx.has_package_prefix("a/b"));
        assert!(idx.has_package_prefix("pkg"));
        assert!(idx.has_package("a/b/c"));
        assert!(idx.has_package("pkg"));
        assert!(idx.class_modified("pkg/MrClass", Symbol::EMPTY).is_some());
        assert!(
            idx.class_modified("pkg/MrClass", Symbol::intern("java.base"))
                .is_some()
        );
        assert!(
            idx.class_modified("pkg/MrClass", Symbol::intern("other.mod"))
                .is_none()
        );
        assert!(idx.class_modified("no/SuchClass", Symbol::EMPTY).is_none());
        assert!(matches!(
            idx.module_of_class("pkg/MrClass"),
            ClassModule::Named(name) if name == "java.base"
        ));
        let plain_idx = ClassPathIndex::from_options(&CompilerOptions {
            no_system: true,
            class_path: vec![mr_jar],
            ..CompilerOptions::default()
        })
        .expect("plain index");
        assert!(matches!(
            plain_idx.module_of_class("pkg/MrClass"),
            ClassModule::Unnamed
        ));
        let rebuilt = plain_idx.with_user_classpath(&opts).expect("rebuilt");
        assert!(rebuilt.has_class("jmodpkg/ModClass"));
    }

    #[test]
    fn test_jdk_home_and_version_detection_helpers() {
        let dir = ristretto_test_util::new_tempdir().expect("tempdir");
        let root = dir.path();
        assert_eq!(parse_jdk_major_version("1.8.0_402"), Some(8));
        assert_eq!(parse_jdk_major_version("25.0.1+8"), Some(25));
        let fake_jdk_lib = root.join("fake_jdk_lib");
        std::fs::create_dir_all(fake_jdk_lib.join("lib")).expect("mkdir lib");
        std::fs::write(fake_jdk_lib.join("lib/rt.jar"), b"").expect("rt.jar");
        assert!(is_valid_jdk_home(&fake_jdk_lib));
        assert_eq!(detect_host_jdk_major(&fake_jdk_lib), None);

        let fake_jdk8 = root.join("fake_jdk8");
        std::fs::create_dir_all(fake_jdk8.join("jre/lib")).expect("mkdir jre/lib");
        std::fs::write(fake_jdk8.join("jre/lib/rt.jar"), b"").expect("jre rt.jar");
        assert!(is_valid_jdk_home(&fake_jdk8));
        assert_eq!(detect_host_jdk_major(&fake_jdk8), Some(8));
    }

    #[test]
    fn test_classpath_module_package_jimage_and_ctsym_queries() {
        let Some(home) = discover_default_java_home() else {
            return;
        };
        let index = ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(home.clone()),
            ..CompilerOptions::default()
        })
        .expect("index");
        let index11 = ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(home.clone()),
            release: Some(SourceVersion::Java11),
            ..CompilerOptions::default()
        })
        .expect("index11");
        let limited = index
            .with_user_classpath(&CompilerOptions {
                java_home: Some(home),
                limit_modules: vec!["java.base".to_string()],
                ..CompilerOptions::default()
            })
            .expect("limited");

        // module_has_package on jimage (unindexed + indexed), ct.sym, limited
        assert!(index.module_has_package("java.base", "java/lang"));
        assert!(!index.module_has_package("java.base", "no/such/pkg"));
        assert!(index11.module_has_package("java.base", "java/util"));
        assert!(!index11.module_has_package("java.base", "no/such/pkg"));
        assert!(!limited.module_has_package("java.xml", "javax/xml/parsers"));

        // package_module, first_package_class, exported_to, has_package, has_package_prefix
        assert!(matches!(
            index.package_module("java/util"),
            ClassModule::Named(m) if m == "java.base"
        ));
        assert!(matches!(
            limited.package_module("javax/xml/parsers"),
            ClassModule::NotFound
        ));
        assert!(index.first_package_class("java/util").is_some());
        assert!(index.has_package("java/util"));
        assert!(index.has_package_prefix("java"));
        assert!(index.has_package_prefix("java/util"));
        assert!(!index.has_package_prefix("zzz/nonexistent"));
        assert!(index.exported_to("java.base", "java/lang", Some("my.mod")));
        assert!(!limited.exported_to("java.xml", "javax/xml/parsers", Some("my.mod")));

        // Force jimage indexing and re-query indexed branches
        if let Some(jimg) = &index.jimage {
            jimg.ensure_indexed();
            assert!(jimage_has_class(jimg, "java/lang/String", "java/lang"));
            assert!(!jimage_has_class(
                jimg,
                "java/lang/NoSuchClassXyz",
                "java/lang"
            ));
            assert!(index.first_package_class("java/util").is_some());
            assert!(index.module_has_package("java.base", "java/lang"));
            assert!(!index.module_has_package("java.base", "no/such/pkg"));
        }

        // Cache hit paths in module_of_class & load_class
        let _ = index.load_class("java/lang/String");
        assert!(matches!(
            index.module_of_class("java/lang/String"),
            ClassModule::Named(m) if m == "java.base"
        ));
        assert!(matches!(
            limited.module_of_class("javax/xml/parsers/DocumentBuilder"),
            ClassModule::NotFound
        ));

        // Directory with nested package & root class + collect_output_packages
        let tmp = ristretto_test_util::new_tempdir().expect("tempdir");
        let dir_root = tmp.path().join("out");
        std::fs::create_dir_all(dir_root.join("a/b")).expect("mkdir a/b");
        std::fs::write(dir_root.join("Root.class"), b"").expect("root");
        std::fs::write(dir_root.join("a/b/Leaf.class"), b"").expect("leaf");
        let dir_idx = ClassPathIndex::from_options(&CompilerOptions {
            no_system: true,
            class_path: vec![dir_root.clone()],
            ..CompilerOptions::default()
        })
        .expect("dir_idx");
        let mut pkgs = AHashSet::new();
        dir_idx.collect_output_packages(&dir_root, "none", &mut pkgs);
        assert!(matches!(dir_idx.package_module(""), ClassModule::Unnamed));
        assert!(matches!(
            dir_idx.package_module("a/b"),
            ClassModule::Unnamed
        ));
        assert_ne!(dir_idx.list_package_classes("").len(), 0);
        assert_ne!(dir_idx.list_package_classes("a/b").len(), 0);
    }
}
