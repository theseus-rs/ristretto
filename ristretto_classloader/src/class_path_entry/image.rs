#[cfg(not(target_family = "wasm"))]
use crate::Class;
use crate::Error::{ArchiveError, ClassNotFound};
use crate::{ClassLoader, Result};
use ahash::{AHashMap, RandomState};
use dashmap::DashMap;
use parking_lot::RwLock;
use ristretto_classfile::ClassFile;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};

/// Lazily-opened handle to a `lib/modules` `jimage` file so 100%-CDS-hit startups avoid opening
/// and memory-mapping the ~150 MiB runtime image unless a CDS miss or resource lookup occurs.
#[derive(Debug)]
struct LazyJImage {
    path: PathBuf,
    init_lock: parking_lot::Mutex<()>,
    image: OnceLock<Arc<ristretto_jimage::Image>>,
}

impl LazyJImage {
    fn new_unopened(path: PathBuf) -> Self {
        Self {
            path,
            init_lock: parking_lot::Mutex::new(()),
            image: OnceLock::new(),
        }
    }

    fn from_opened(path: PathBuf, image: Arc<ristretto_jimage::Image>) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(image);
        Self {
            path,
            init_lock: parking_lot::Mutex::new(()),
            image: cell,
        }
    }

    fn get(&self) -> Result<&Arc<ristretto_jimage::Image>> {
        if let Some(image) = self.image.get() {
            return Ok(image);
        }
        let _guard = self.init_lock.lock();
        if let Some(image) = self.image.get() {
            return Ok(image);
        }
        let opened = Arc::new(
            ristretto_jimage::Image::from_file(&self.path)
                .map_err(|error| ArchiveError(error.to_string()))?,
        );
        let _ = self.image.set(opened);
        self.image
            .get()
            .ok_or_else(|| ArchiveError("failed to initialize jimage handle".to_owned()))
    }
}

type ClassCache = DashMap<Box<str>, Arc<ClassFile<'static>>, RandomState>;

/// Pre-indexed `jimage` module names and `(package, module_index)` pairs exported for CDS archives.
pub type CdsPackageIndex = (Vec<String>, Vec<(String, u16)>);

pub(crate) type SharedJImageModules = (Arc<ristretto_jimage::Image>, Option<Arc<[String]>>);

#[derive(Debug)]
enum CdsBlobBytes {
    Slice(Arc<[u8]>),
    #[expect(
        clippy::rc_buffer,
        reason = "takes ownership of std::fs::read Vec without copying multi-megabyte CDS payload"
    )]
    Owned(Arc<Vec<u8>>),
}

impl CdsBlobBytes {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Slice(bytes) => bytes,
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }
}

type FullPackageIndex = (AHashMap<Box<str>, u16>, Arc<[String]>, Arc<[String]>);

/// Shared `Arc<str>` singleton for `"java.base"` to avoid per-package string allocations.
fn java_base_arc() -> Arc<str> {
    static JAVA_BASE: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(JAVA_BASE.get_or_init(|| Arc::<str>::from("java.base")))
}

/// Returns `true` for package prefixes where most classes reside in `java.base`, allowing a
/// single direct `/java.base/<name>.class` lookup to bypass `/packages/<dotted>` probing.
#[inline]
fn is_likely_java_base_package(package: &str) -> bool {
    package.starts_with("java/")
        || package.starts_with("jdk/")
        || package.starts_with("sun/")
        || package.starts_with("javax/")
}

/// Builds a `jimage` class resource path `/<module>/<name>.class`.
#[inline]
fn build_jimage_class_path(module: &str, name: &str) -> String {
    let mut full_name = String::with_capacity(module.len() + name.len() + 8);
    full_name.push('/');
    full_name.push_str(module);
    full_name.push('/');
    full_name.push_str(name);
    full_name.push_str(".class");
    full_name
}

/// On-demand package-to-module index for a `jimage` file.
///
/// Individual package lookups resolve in `O(1)` via `jimage::Image::find_package_modules` without
/// scanning the full image table; the complete `(packages, modules, root_modules)` table is built
/// lazily only when CDS export or full module discovery requests it.
#[derive(Debug)]
struct PackageIndex {
    package_cache: DashMap<Box<str>, Option<Arc<str>>, RandomState>,
    full_index: OnceLock<FullPackageIndex>,
    full_init_lock: parking_lot::Mutex<()>,
}

/// Result of checking the per-package module cache without touching `jimage`.
enum CachedPackageModule {
    Found(Arc<str>),
    Missing,
    Uncached,
}

/// Lock-free fast-path check for core `java.base` packages that are always hosted in `java.base`
/// across JDK 9..25, avoiding `DashMap` shard locking on hot bootstrap class loads.
#[inline]
fn is_core_java_base_package(package: &str) -> bool {
    matches!(
        package,
        "java/lang"
            | "java/lang/annotation"
            | "java/lang/constant"
            | "java/lang/foreign"
            | "java/lang/invoke"
            | "java/lang/module"
            | "java/lang/ref"
            | "java/lang/reflect"
            | "java/lang/runtime"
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
            | "java/util/concurrent/atomic"
            | "java/util/concurrent/locks"
            | "java/util/function"
            | "java/util/regex"
            | "java/util/stream"
            | "java/util/zip"
            | "jdk/internal/access"
            | "jdk/internal/loader"
            | "jdk/internal/misc"
            | "jdk/internal/module"
            | "jdk/internal/reflect"
            | "jdk/internal/util"
            | "jdk/internal/vm"
    )
}

impl PackageIndex {
    fn new() -> Self {
        Self {
            package_cache: DashMap::with_hasher_and_shard_amount(RandomState::new(), 16),
            full_index: OnceLock::new(),
            full_init_lock: parking_lot::Mutex::new(()),
        }
    }

    #[inline]
    fn lookup_cached(&self, package: &str) -> CachedPackageModule {
        if is_core_java_base_package(package) {
            return CachedPackageModule::Found(java_base_arc());
        }
        match self.package_cache.get(package) {
            Some(entry) => match entry.value() {
                Some(module) => CachedPackageModule::Found(Arc::clone(module)),
                None => CachedPackageModule::Missing,
            },
            None => CachedPackageModule::Uncached,
        }
    }

    #[inline]
    fn cache_java_base(&self, package: &str) {
        if !is_core_java_base_package(package) {
            self.package_cache
                .insert(Box::from(package), Some(java_base_arc()));
        }
    }

    fn resolve_module(&self, lazy_image: &LazyJImage, package: &str) -> Result<Option<Arc<str>>> {
        if package.is_empty() {
            return Ok(None);
        }
        if is_core_java_base_package(package) {
            return Ok(Some(java_base_arc()));
        }
        if let Some(cached) = self.package_cache.get(package) {
            return Ok(cached.value().clone());
        }
        if let Some((packages, modules, _)) = self.full_index.get() {
            let resolved = packages
                .get(package)
                .and_then(|&idx| modules.get(usize::from(idx)))
                .map(|m| Arc::<str>::from(m.as_str()));
            self.package_cache
                .insert(Box::from(package), resolved.clone());
            return Ok(resolved);
        }

        let dotted = package.replace('/', ".");
        let resolved = lazy_image
            .get()?
            .find_package_modules(&dotted)
            .map_err(|error| ArchiveError(error.to_string()))?
            .and_then(|entries| {
                entries
                    .into_iter()
                    .find(|(_, is_empty)| !*is_empty)
                    .map(|(module, _)| Arc::<str>::from(module))
            });
        self.package_cache
            .insert(Box::from(package), resolved.clone());
        Ok(resolved)
    }

    fn ensure_full(&self, lazy_image: &LazyJImage) -> Result<&FullPackageIndex> {
        if let Some(index) = self.full_index.get() {
            return Ok(index);
        }
        let _guard = self.full_init_lock.lock();
        if let Some(index) = self.full_index.get() {
            return Ok(index);
        }
        let ((modules, pkg_entries), root_modules) =
            lazy_image
                .get()?
                .package_and_root_modules()
                .map_err(|error| ArchiveError(error.to_string()))?;
        let mut packages =
            AHashMap::with_capacity_and_hasher(pkg_entries.len(), RandomState::new());
        for (package, module_index) in pkg_entries {
            packages.entry(Box::from(package)).or_insert(module_index);
        }
        let _ = self
            .full_index
            .set((packages, Arc::from(modules), Arc::from(root_modules)));
        self.full_index
            .get()
            .ok_or_else(|| ArchiveError("failed to initialize jimage package index".to_owned()))
    }

    fn cached_root_modules(&self) -> Option<Arc<[String]>> {
        self.full_index.get().map(|(_, _, roots)| Arc::clone(roots))
    }
}

/// Contiguous pre-extracted bootstrap classfile payload loaded from a Class Data Sharing archive.
#[derive(Debug)]
struct CdsClassBlob {
    bytes: CdsBlobBytes,
    modules: Arc<[String]>,
    entries: AHashMap<Box<str>, (usize, usize, u16)>,
}

impl CdsClassBlob {
    #[inline]
    fn get_bytes(&self, class_name: &str) -> Option<&[u8]> {
        let &(offset, len, _) = self.entries.get(class_name)?;
        self.bytes.as_slice().get(offset..offset.checked_add(len)?)
    }

    #[inline]
    fn module_name(&self, class_name: &str) -> Option<&str> {
        let &(_, _, mod_idx) = self.entries.get(class_name)?;
        self.modules.get(usize::from(mod_idx)).map(String::as_str)
    }
}

/// Handle returned by [`Image::seed_cds_archive_v5`] allowing the VM to attach parallel
/// background `ClassFile` + `Class` + `FastCode` pre-construction directly to the bootstrap
/// [`ClassLoader`].
#[derive(Debug)]
pub struct CdsPrebuildSeed {
    pub(crate) ordered_names: Arc<[Box<str>]>,
    ordered_ranges: Arc<[(usize, usize)]>,
    ordered_mod_indices: Arc<[u16]>,
    ordered_warm_methods: Arc<[Box<[u16]>]>,
    cds_blob: Arc<CdsClassBlob>,
    classes: Arc<ClassCache>,
}

impl CdsPrebuildSeed {
    #[cfg(not(target_family = "wasm"))]
    fn adaptive_worker_count(class_count: usize) -> usize {
        let avail = std::thread::available_parallelism()
            .map_or(2, std::num::NonZeroUsize::get)
            .clamp(1, 6);
        let scaled = (class_count / 48).clamp(2, 6);
        scaled.min(avail).min(class_count).max(1)
    }

    /// Spawns background work-stealing workers that pre-parse `ClassFile`s into the shared
    /// `Image` cache without constructing VM-specific `Class` instances.
    pub fn spawn_classfile_workers(self) {
        #[cfg(not(target_family = "wasm"))]
        if !self.ordered_names.is_empty() {
            let workers = Self::adaptive_worker_count(self.ordered_names.len());
            let next_index = Arc::new(AtomicUsize::new(0));
            for worker_id in 0..workers {
                let names = Arc::clone(&self.ordered_names);
                let ranges = Arc::clone(&self.ordered_ranges);
                let cursor = Arc::clone(&next_index);
                let blob = Arc::clone(&self.cds_blob);
                let weak_classes = Arc::downgrade(&self.classes);
                let _ = std::thread::Builder::new()
                    .name(format!("ristretto-cds-{worker_id}"))
                    .spawn(move || {
                        loop {
                            let idx = cursor.fetch_add(1, Ordering::Relaxed);
                            let Some(name) = names.get(idx) else {
                                return;
                            };
                            let Some(classes) = weak_classes.upgrade() else {
                                return;
                            };
                            if classes.contains_key(name.as_ref()) {
                                continue;
                            }
                            let raw = ranges
                                .get(idx)
                                .and_then(|&(off, len)| {
                                    blob.bytes.as_slice().get(off..off.checked_add(len)?)
                                })
                                .or_else(|| blob.get_bytes(name.as_ref()));
                            if let Some(raw) = raw
                                && let Ok(cf) = ClassFile::from_bytes(raw)
                            {
                                classes.entry(name.clone()).or_insert_with(|| Arc::new(cf));
                            }
                        }
                    });
            }
        }
        #[cfg(target_family = "wasm")]
        let _ = self;
    }

    /// Spawns background work-stealing workers that pre-parse `ClassFile`s and pre-construct
    /// immutable `Arc<Class>` metadata (fields, methods, `MethodSet`, and module name) directly
    /// for the bootstrap [`ClassLoader`].
    pub(crate) fn spawn_class_workers(
        self,
        weak_loader: &Weak<ClassLoader>,
        prebuilt: &Arc<crate::class_loader::CdsPrebuiltClasses>,
    ) {
        #[cfg(not(target_family = "wasm"))]
        if !self.ordered_names.is_empty() {
            let workers = Self::adaptive_worker_count(self.ordered_names.len());
            let next_index = Arc::new(AtomicUsize::new(0));
            for worker_id in 0..workers {
                let names = Arc::clone(&self.ordered_names);
                let ranges = Arc::clone(&self.ordered_ranges);
                let mod_indices = Arc::clone(&self.ordered_mod_indices);
                let warm_methods = Arc::clone(&self.ordered_warm_methods);
                let cursor = Arc::clone(&next_index);
                let blob = Arc::clone(&self.cds_blob);
                let weak_classes = Arc::downgrade(&self.classes);
                let loader = weak_loader.clone();
                let target = Arc::clone(prebuilt);
                let _ = std::thread::Builder::new()
                    .name(format!("ristretto-cds-{worker_id}"))
                    .spawn(move || {
                        let blob_slice = blob.bytes.as_slice();
                        let modules = blob.modules.as_ref();
                        loop {
                            let idx = cursor.fetch_add(1, Ordering::Relaxed);
                            let Some(name) = names.get(idx) else {
                                return;
                            };
                            if loader.strong_count() == 0 {
                                return;
                            }
                            let Some(classes) = weak_classes.upgrade() else {
                                return;
                            };
                            let cf = if let Some(existing) = classes.get(name.as_ref()) {
                                Arc::clone(existing.value())
                            } else {
                                let raw = ranges
                                    .get(idx)
                                    .and_then(|&(off, len)| {
                                        blob_slice.get(off..off.checked_add(len)?)
                                    })
                                    .or_else(|| blob.get_bytes(name.as_ref()));
                                let Some(raw) = raw else {
                                    continue;
                                };
                                let Ok(parsed) = ClassFile::from_bytes(raw) else {
                                    continue;
                                };
                                let arc = Arc::new(parsed);
                                classes.insert(name.clone(), Arc::clone(&arc));
                                arc
                            };

                            // Leave JFR event hierarchy classes for load-time JFR preparation.
                            let maybe_jfr = crate::jfr::is_jfr_event_base(name.as_ref())
                                || name.starts_with("jdk/jfr/")
                                || name.starts_with("jdk/internal/event/")
                                || (cf.super_class != 0
                                    && cf.constant_pool.try_get_class(cf.super_class).is_ok_and(
                                        |s| {
                                            let s = s.to_str_lossy();
                                            crate::jfr::is_jfr_event_base(&s)
                                                || s.starts_with("jdk/jfr/")
                                                || s.starts_with("jdk/internal/event/")
                                        },
                                    ));
                            if maybe_jfr {
                                continue;
                            }

                            if let Ok(class) = Class::from_shared(Some(loader.clone()), cf) {
                                if let Some(&mod_idx) = mod_indices.get(idx)
                                    && let Some(module_name) = modules.get(usize::from(mod_idx))
                                {
                                    let _ = class.set_module_name_str(Some(module_name.as_str()));
                                }
                                target.insert(name.clone(), Arc::clone(&class));
                                if let Some(warm) = warm_methods.get(idx)
                                    && !warm.is_empty()
                                {
                                    class.warm_fast_code_methods(warm);
                                }
                            }
                        }
                    });
            }
        }
        #[cfg(target_family = "wasm")]
        let _ = (self, weak_loader, prebuilt);
    }
}

#[derive(Clone)]
struct CachedImage {
    image: Arc<LazyJImage>,
    package_index: Arc<PackageIndex>,
    classes: Arc<ClassCache>,
    cds_blob: Option<Arc<CdsClassBlob>>,
}

/// Runtime images are immutable for the lifetime of a VM process. Reusing the parsed image, its
/// package index, and parsed class templates avoids repeating that work for every VM instance.
static IMAGE_CACHE: LazyLock<RwLock<AHashMap<OsString, CachedImage>>> =
    LazyLock::new(|| RwLock::new(AHashMap::new()));

/// A jimage in the class path.
#[derive(Debug)]
pub struct Image {
    name: OsString,
    #[expect(clippy::struct_field_names)]
    image: Arc<LazyJImage>,
    package_index: Arc<PackageIndex>,
    classes: Arc<ClassCache>,
    cds_blob: Option<Arc<CdsClassBlob>>,
}

impl Image {
    /// Create new image from a path.
    ///
    /// # Errors
    ///
    /// if the image cannot be read.
    pub fn new<S: AsRef<OsStr>>(path: S) -> Result<Self> {
        let path = path.as_ref();
        let cached = IMAGE_CACHE.read().get(path).cloned();
        if let Some(cached) = cached {
            return Ok(Self {
                name: path.to_os_string(),
                image: cached.image,
                package_index: cached.package_index,
                classes: cached.classes,
                cds_blob: cached.cds_blob,
            });
        }

        // Keep the write lock while constructing the entry so concurrent VM startups do not each
        // open the same runtime image.
        let mut cache = IMAGE_CACHE.write();
        if let Some(cached) = cache.get(path).cloned() {
            return Ok(Self {
                name: path.to_os_string(),
                image: cached.image,
                package_index: cached.package_index,
                classes: cached.classes,
                cds_blob: cached.cds_blob,
            });
        }

        let image_path = PathBuf::from(path);
        let image = ristretto_jimage::Image::from_file(image_path.as_path())
            .map_err(|error| ArchiveError(error.to_string()))?;

        let cached = CachedImage {
            image: Arc::new(LazyJImage::from_opened(image_path, Arc::new(image))),
            package_index: Arc::new(PackageIndex::new()),
            classes: Arc::new(DashMap::with_hasher_and_shard_amount(
                RandomState::new(),
                16,
            )),
            cds_blob: None,
        };
        cache.insert(path.to_os_string(), cached.clone());

        Ok(Self {
            name: path.to_os_string(),
            image: cached.image,
            package_index: cached.package_index,
            classes: cached.classes,
            cds_blob: None,
        })
    }

    /// Pre-seeds the process-wide `jimage` cache for `path` from a validated Class Data Sharing
    /// archive, skipping `jimage::Image::package_modules()` scanning and serving archived
    /// bootstrap classes directly from memory (with background parallel pre-parsing on native).
    ///
    /// If `path` is already cached without a CDS class blob (for example when opened earlier
    /// before CDS was configured), attaches the CDS class blob and kicks off background parallel
    /// pre-parsing for any not-yet-parsed bootstrap classes.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying `jimage` file cannot be opened.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "preserves public CDS archive preload signature"
    )]
    pub fn preload_cds_archive(
        path: &std::path::Path,
        modules: Vec<String>,
        pkg_entries: Vec<(String, u16)>,
        class_blob: Arc<[u8]>,
        class_entries: Vec<(String, usize, usize)>,
    ) -> Result<()> {
        let entries = Self::attach_mod_indices(
            &pkg_entries,
            class_entries
                .into_iter()
                .map(|(n, o, l)| (n, o, l, Vec::new())),
        );
        let seed =
            Self::seed_cds_archive_inner(path, modules, CdsBlobBytes::Slice(class_blob), entries);
        seed.spawn_classfile_workers();
        Ok(())
    }

    /// Seeds the process-wide `jimage` cache from a CDS v5 buffer carrying per-class module
    /// indices directly, avoiding eager Section-1 package map decoding and allocation.
    ///
    /// # Errors
    ///
    /// Returns an error if the cache cannot be seeded.
    pub fn seed_cds_archive_v5(
        path: &std::path::Path,
        modules: Vec<String>,
        class_blob: Arc<Vec<u8>>,
        class_entries: Vec<(String, usize, usize, u16, Vec<u16>)>,
    ) -> Result<CdsPrebuildSeed> {
        Ok(Self::seed_cds_archive_inner(
            path,
            modules,
            CdsBlobBytes::Owned(class_blob),
            class_entries,
        ))
    }

    fn attach_mod_indices(
        pkg_entries: &[(String, u16)],
        class_entries: impl IntoIterator<Item = (String, usize, usize, Vec<u16>)>,
    ) -> Vec<(String, usize, usize, u16, Vec<u16>)> {
        let mut packages =
            AHashMap::with_capacity_and_hasher(pkg_entries.len(), RandomState::new());
        for (pkg, mod_idx) in pkg_entries {
            packages.entry(pkg.as_str()).or_insert(*mod_idx);
        }
        class_entries
            .into_iter()
            .map(|(name, offset, len, warm)| {
                let (package, _) = name.rsplit_once('/').unwrap_or(("", name.as_str()));
                let mod_idx = packages.get(package).copied().unwrap_or(u16::MAX);
                (name, offset, len, mod_idx, warm)
            })
            .collect()
    }

    fn seed_cds_archive_inner(
        path: &std::path::Path,
        modules: Vec<String>,
        class_blob: CdsBlobBytes,
        class_entries: Vec<(String, usize, usize, u16, Vec<u16>)>,
    ) -> CdsPrebuildSeed {
        let mut ordered_names_vec = Vec::with_capacity(class_entries.len());
        let mut ordered_ranges_vec = Vec::with_capacity(class_entries.len());
        let mut ordered_mod_vec = Vec::with_capacity(class_entries.len());
        let mut ordered_warm_vec = Vec::with_capacity(class_entries.len());
        let mut entries =
            AHashMap::with_capacity_and_hasher(class_entries.len(), RandomState::new());
        for (name, offset, len, mod_idx, warm) in class_entries {
            let boxed_name: Box<str> = Box::from(name);
            ordered_names_vec.push(boxed_name.clone());
            ordered_ranges_vec.push((offset, len));
            ordered_mod_vec.push(mod_idx);
            ordered_warm_vec.push(warm.into_boxed_slice());
            entries.insert(boxed_name, (offset, len, mod_idx));
        }
        let ordered_names: Arc<[Box<str>]> = Arc::from(ordered_names_vec);
        let ordered_ranges: Arc<[(usize, usize)]> = Arc::from(ordered_ranges_vec);
        let ordered_mod_indices: Arc<[u16]> = Arc::from(ordered_mod_vec);
        let ordered_warm_methods: Arc<[Box<[u16]>]> = Arc::from(ordered_warm_vec);
        let cds_blob = Arc::new(CdsClassBlob {
            bytes: class_blob,
            modules: Arc::from(modules),
            entries,
        });

        // Always keep `CdsPrebuildSeed` paired with its own `cds_blob` and module table so
        // loading a second distinct CDS archive for the same `jimage` path never mixes one
        // archive's `(offset, len)` ranges or module indices with another archive's bytes/modules.
        let mut cache = IMAGE_CACHE.write();
        let classes = if let Some(existing) = cache.get_mut(path.as_os_str()) {
            existing.cds_blob = Some(Arc::clone(&cds_blob));
            Arc::clone(&existing.classes)
        } else {
            let classes = Arc::new(DashMap::with_hasher_and_shard_amount(RandomState::new(), 8));
            let cached = CachedImage {
                image: Arc::new(LazyJImage::new_unopened(path.to_path_buf())),
                package_index: Arc::new(PackageIndex::new()),
                classes: Arc::clone(&classes),
                cds_blob: Some(Arc::clone(&cds_blob)),
            };
            cache.insert(path.as_os_str().to_os_string(), cached);
            classes
        };
        drop(cache);

        CdsPrebuildSeed {
            ordered_names,
            ordered_ranges,
            ordered_mod_indices,
            ordered_warm_methods,
            cds_blob,
            classes,
        }
    }

    /// Exports the cached `(modules, packages)` index for `path` (opening the `jimage` if not
    /// already cached) for writing into a Class Data Sharing archive.
    ///
    /// # Errors
    ///
    /// Returns an error if the `jimage` file cannot be opened.
    pub fn export_cds_index(path: &std::path::Path) -> Result<CdsPackageIndex> {
        let img = Self::new(path)?;
        let (pkg_map, modules_arc, _) = img.package_index.ensure_full(&img.image)?;
        let modules = modules_arc.to_vec();
        let mut packages: Vec<(String, u16)> = pkg_map
            .iter()
            .map(|(pkg, &idx)| (pkg.to_string(), idx))
            .collect();
        packages.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok((modules, packages))
    }

    /// Returns `true` if `path` has already been preloaded from a Class Data Sharing archive in
    /// the process-wide `IMAGE_CACHE`.
    #[must_use]
    pub fn has_cds_loaded(path: &std::path::Path) -> bool {
        IMAGE_CACHE
            .read()
            .get(path.as_os_str())
            .is_some_and(|entry| entry.cds_blob.is_some())
    }

    /// Removes `path` from the process-wide `IMAGE_CACHE` (used when resetting state between
    /// cold-start CDS tests).
    pub fn clear_cache_for_path(path: &std::path::Path) {
        IMAGE_CACHE.write().remove(path.as_os_str());
    }

    /// Returns a shared handle to the underlying `ristretto_jimage::Image` for `path`, reusing
    /// the process-wide `IMAGE_CACHE` entry when available so module discovery and class loading
    /// never open or copy the `lib/modules` index prefix more than once.
    pub(crate) fn shared_jimage(path: &std::path::Path) -> Result<Arc<ristretto_jimage::Image>> {
        let cached = IMAGE_CACHE.read().get(path.as_os_str()).cloned();
        if let Some(cached) = cached {
            return Ok(Arc::clone(cached.image.get()?));
        }
        Ok(Arc::clone(Self::new(path)?.image.get()?))
    }

    /// Returns the shared `ristretto_jimage::Image` handle together with cached root module names
    /// when already scanned.
    pub(crate) fn shared_jimage_and_root_modules(
        path: &std::path::Path,
    ) -> Result<SharedJImageModules> {
        let cached = IMAGE_CACHE.read().get(path.as_os_str()).cloned();
        if let Some(cached) = cached {
            return Ok((
                Arc::clone(cached.image.get()?),
                cached.package_index.cached_root_modules(),
            ));
        }
        let img = Self::new(path)?;
        Ok((
            Arc::clone(img.image.get()?),
            img.package_index.cached_root_modules(),
        ))
    }

    /// Resolves the `jimage` module name owning `class_name` (in internal `/` format) without
    /// scanning the full image table or loading `ResolvedConfiguration`.
    pub(crate) fn module_name_for_class(&self, class_name: &str) -> Option<Arc<str>> {
        if let Some(blob) = &self.cds_blob
            && let Some(module) = blob.module_name(class_name)
        {
            return Some(Arc::<str>::from(module));
        }
        let (package, _) = class_name.rsplit_once('/')?;
        self.package_index
            .resolve_module(&self.image, package)
            .ok()
            .flatten()
    }

    /// Get the name of the image.
    #[must_use]
    pub fn name(&self) -> &OsString {
        &self.name
    }

    /// Resolves and reads the raw `jimage` resource for `name`, probing `/java.base/<name>.class`
    /// directly on likely `java.base` packages before falling back to `/packages/<dotted>` lookup.
    fn load_jimage_class_bytes(&self, name: &str) -> Result<Vec<u8>> {
        let Some((package, _class_name)) = name.rsplit_once('/') else {
            return Err(ClassNotFound(name.to_string()));
        };
        let image = self.image.get()?;
        match self.package_index.lookup_cached(package) {
            CachedPackageModule::Found(module) => {
                let full_name = build_jimage_class_path(&module, name);
                let resource = image
                    .get_resource(&full_name)
                    .map_err(|error| ArchiveError(error.to_string()))?;
                return Ok(resource.data().to_vec());
            }
            CachedPackageModule::Missing => return Err(ClassNotFound(name.to_string())),
            CachedPackageModule::Uncached => {}
        }
        if is_likely_java_base_package(package) {
            let full_name = build_jimage_class_path("java.base", name);
            if let Ok(resource) = image.get_resource(&full_name) {
                self.package_index.cache_java_base(package);
                return Ok(resource.data().to_vec());
            }
        }
        let Some(module) = self.package_index.resolve_module(&self.image, package)? else {
            return Err(ClassNotFound(name.to_string()));
        };
        let full_name = build_jimage_class_path(&module, name);
        let resource = image
            .get_resource(&full_name)
            .map_err(|error| ArchiveError(error.to_string()))?;
        Ok(resource.data().to_vec())
    }

    /// Resolves and parses a `ClassFile` directly from `jimage`, probing `/java.base/<name>.class`
    /// on likely `java.base` packages without copying resource bytes or probing `/packages/`.
    fn load_jimage_class_file(&self, name: &str) -> Result<ClassFile<'static>> {
        let Some((package, _class_name)) = name.rsplit_once('/') else {
            return Err(ClassNotFound(name.to_string()));
        };
        let image = self.image.get()?;
        match self.package_index.lookup_cached(package) {
            CachedPackageModule::Found(module) => {
                let full_name = build_jimage_class_path(&module, name);
                let resource = image
                    .get_resource(&full_name)
                    .map_err(|error| ArchiveError(error.to_string()))?;
                return ClassFile::from_bytes(resource.data()).map_err(Into::into);
            }
            CachedPackageModule::Missing => return Err(ClassNotFound(name.to_string())),
            CachedPackageModule::Uncached => {}
        }
        if is_likely_java_base_package(package) {
            let full_name = build_jimage_class_path("java.base", name);
            if let Ok(resource) = image.get_resource(&full_name) {
                self.package_index.cache_java_base(package);
                return ClassFile::from_bytes(resource.data()).map_err(Into::into);
            }
        }
        let Some(module) = self.package_index.resolve_module(&self.image, package)? else {
            return Err(ClassNotFound(name.to_string()));
        };
        let full_name = build_jimage_class_path(&module, name);
        let resource = image
            .get_resource(&full_name)
            .map_err(|error| ArchiveError(error.to_string()))?;
        ClassFile::from_bytes(resource.data()).map_err(Into::into)
    }

    /// Read raw class file bytes directly from the underlying `jimage` (`lib/modules`), bypassing
    /// any previously seeded CDS class blob.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read from `jimage`.
    pub fn read_jimage_class_bytes(&self, name: &str) -> Result<Vec<u8>> {
        self.load_jimage_class_bytes(name)
    }

    /// Read raw class file bytes from the image without mutating the shared image cache.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    #[expect(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn read_class_bytes<S: AsRef<str>>(&self, name: S) -> Result<Vec<u8>> {
        let name = name.as_ref();
        if let Some(blob) = &self.cds_blob
            && let Some(raw) = blob.get_bytes(name)
        {
            return Ok(raw.to_vec());
        }
        self.load_jimage_class_bytes(name)
    }

    /// Read a class from the image.
    ///
    /// # Errors
    ///
    /// if the class file is not found or cannot be read.
    pub async fn read_class<S: AsRef<str>>(&self, name: S) -> Result<ClassFile<'static>> {
        Ok(Arc::unwrap_or_clone(self.read_class_shared(name).await?))
    }

    #[expect(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub(crate) async fn read_class_shared<S: AsRef<str>>(
        &self,
        name: S,
    ) -> Result<Arc<ClassFile<'static>>> {
        let name = name.as_ref();
        if let Some(class_file) = self
            .classes
            .get(name)
            .map(|entry| Arc::clone(entry.value()))
        {
            return Ok(class_file);
        }

        if let Some(blob) = &self.cds_blob
            && let Some(raw) = blob.get_bytes(name)
        {
            let class_file = Arc::new(ClassFile::from_bytes(raw)?);
            let cached_class_file = match self.classes.entry(Box::from(name)) {
                dashmap::mapref::entry::Entry::Occupied(entry) => Arc::clone(entry.get()),
                dashmap::mapref::entry::Entry::Vacant(entry) => {
                    let cached_class_file = Arc::clone(&class_file);
                    entry.insert(class_file);
                    cached_class_file
                }
            };
            return Ok(cached_class_file);
        }

        let class_file = Arc::new(self.load_jimage_class_file(name)?);
        let cached_class_file = match self.classes.entry(Box::from(name)) {
            dashmap::mapref::entry::Entry::Occupied(entry) => Arc::clone(entry.get()),
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                let cached_class_file = Arc::clone(&class_file);
                entry.insert(class_file);
                cached_class_file
            }
        };
        Ok(cached_class_file)
    }

    /// Read a resource from the image.
    ///
    /// # Errors
    ///
    /// if the resource cannot be read.
    #[expect(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn read_resource<S: AsRef<str>>(
        &self,
        module: Option<&str>,
        name: S,
    ) -> Result<Option<Vec<u8>>> {
        let name = name.as_ref().trim_start_matches('/');
        let Some(module) = module else {
            return Ok(None);
        };

        let mut full_name = String::with_capacity(module.len() + name.len() + 2);
        full_name.push('/');
        full_name.push_str(module);
        full_name.push('/');
        full_name.push_str(name);

        let Ok(image) = self.image.get() else {
            return Ok(None);
        };
        let Ok(resource) = image.get_resource(&full_name) else {
            return Ok(None);
        };
        Ok(Some(resource.data().to_vec()))
    }

    /// Get the class names in the image.
    ///
    /// # Errors
    ///
    /// if the class names cannot be read.
    #[expect(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn class_names(&self) -> Result<Vec<String>> {
        let entries = self
            .image
            .get()?
            .list_entries()
            .map_err(|error| ArchiveError(error.to_string()))?;
        let mut classes = Vec::with_capacity(entries.len());
        for entry in &entries {
            if let Some((_module, _package, class_name)) =
                parse_jimage_class_entry(entry.full_name())
            {
                classes.push(class_name.to_string());
            }
        }
        classes.sort();
        Ok(classes)
    }
}

/// Parses a `JImage` resource full name (e.g. `/java.base/java/lang/Object.class`) into
/// `(module, package, class_name)` for non-`module-info` `.class` entries.
fn parse_jimage_class_entry(full_name: &str) -> Option<(&str, &str, &str)> {
    let (module, rest) = if let Some(stripped) = full_name.strip_prefix('/') {
        stripped.split_once('/').unwrap_or(("", stripped))
    } else {
        ("", full_name)
    };
    let class_name = rest.strip_suffix(".class")?;
    let (package, base) = class_name.rsplit_once('/').unwrap_or(("", class_name));
    if base == "module-info" {
        return None;
    }
    Some((module, package, class_name))
}

impl Clone for Image {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            image: Arc::clone(&self.image),
            package_index: Arc::clone(&self.package_index),
            classes: Arc::clone(&self.classes),
            cds_blob: self.cds_blob.clone(),
        }
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::default_class_loader;

    #[tokio::test]
    async fn test_new() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());
        let image = Image::new(&image_path)?;
        assert_eq!(image.name(), image_path.as_os_str());
        let cached_image = Image::new(&image_path)?;
        assert_eq!(image, cached_image);
        assert!(Arc::ptr_eq(&image.image, &cached_image.image));
        assert!(Arc::ptr_eq(
            &image.package_index,
            &cached_image.package_index
        ));
        assert!(Arc::ptr_eq(&image.classes, &cached_image.classes));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());
        let image = Image::new(&image_path)?;
        let class_file = image.read_class("java/lang/Object").await?;
        assert_eq!("java/lang/Object", class_file.class_name()?);
        assert!(image.classes.contains_key("java/lang/Object"));
        let cached_class_file = image.read_class("java/lang/Object").await?;
        assert_eq!(class_file, cached_class_file);
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());
        let image = Image::new(&image_path)?;
        let class_names = image.class_names().await?;
        assert!(class_names.contains(&"java/lang/Object".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_inner_class() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());
        let image = Image::new(&image_path)?;
        let class_file = image.read_class("java/io/ObjectInputFilter$Config").await?;
        assert_eq!("java/io/ObjectInputFilter$Config", class_file.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_read_resource() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());
        let image = Image::new(&image_path)?;
        assert!(
            image
                .read_resource(Some("java.base"), "/java/lang/Object.class")
                .await?
                .is_some()
        );
        assert!(
            image
                .read_resource(Some("java.base"), "missing.resource")
                .await?
                .is_none()
        );
        assert!(
            image
                .read_resource(None, "java/lang/Object.class")
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cds_preload_export_and_blob_read() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        assert!(image_path.exists());

        let (modules, packages) = Image::export_cds_index(&image_path)?;
        assert_ne!(modules.len(), 0);
        assert_ne!(packages.len(), 0);

        let baseline = Image::new(&image_path)?;
        let object_bytes = baseline.read_class_bytes("java/lang/Object").await?;
        assert_ne!(object_bytes.len(), 0);

        let blob: Arc<[u8]> = Arc::from(object_bytes.as_slice());
        let entries = vec![("java/lang/Object".to_owned(), 0usize, object_bytes.len())];
        // Attach CDS onto an already-cached Image without clearing it first.
        Image::preload_cds_archive(
            &image_path,
            modules.clone(),
            packages.clone(),
            Arc::clone(&blob),
            entries.clone(),
        )?;
        assert!(Image::has_cds_loaded(&image_path));

        // Cold preload path after clearing the process-wide cache.
        Image::clear_cache_for_path(&image_path);
        assert!(!Image::has_cds_loaded(&image_path));
        Image::preload_cds_archive(
            &image_path,
            modules.clone(),
            packages.clone(),
            Arc::clone(&blob),
            entries.clone(),
        )?;
        // Second call hits the already-cached early return cleanly.
        Image::preload_cds_archive(&image_path, modules, packages, blob, entries)?;
        assert!(Image::has_cds_loaded(&image_path));

        let preloaded = Image::new(&image_path)?;
        assert_eq!(
            preloaded.read_class_bytes("java/lang/Object").await?,
            object_bytes
        );
        let parsed = preloaded.read_class("java/lang/Object").await?;
        assert_eq!("java/lang/Object", parsed.class_name()?);
        assert_eq!(
            preloaded
                .module_name_for_class("java/lang/Object")
                .as_deref(),
            Some("java.base")
        );
        assert_eq!(preloaded, preloaded.clone());

        // Exercise shared_jimage / shared_jimage_and_root_modules on both cold and cached paths,
        // plus non-java.base package resolution, missing package caching, and CDS v5 seeding.
        assert_jimage_resolution_and_v5_paths(&image_path, &object_bytes).await?;
        Ok(())
    }

    async fn assert_jimage_resolution_and_v5_paths(
        image_path: &std::path::Path,
        object_bytes: &[u8],
    ) -> Result<()> {
        Image::clear_cache_for_path(image_path);
        let cold_jimage = Image::shared_jimage(image_path)?;
        let cached_jimage = Image::shared_jimage(image_path)?;
        assert!(Arc::ptr_eq(&cold_jimage, &cached_jimage));

        Image::clear_cache_for_path(image_path);
        let (jimage_cold, roots_cold) = Image::shared_jimage_and_root_modules(image_path)?;
        assert!(roots_cold.is_none());
        let (jimage_warm, _) = Image::shared_jimage_and_root_modules(image_path)?;
        assert!(Arc::ptr_eq(&jimage_cold, &jimage_warm));

        let fresh = Image::new(image_path)?;
        assert!(fresh.read_class_bytes("NoPackageClass").await.is_err());
        assert!(
            fresh
                .read_class_bytes("com/nonexistent/Missing")
                .await
                .is_err()
        );
        // Second lookup hits CachedPackageModule::Missing.
        assert!(
            fresh
                .read_class_bytes("com/nonexistent/Missing")
                .await
                .is_err()
        );
        assert!(fresh.read_class("com/nonexistent/Missing").await.is_err());
        // Non-java.base module lookup exercises resolve_module and CachedPackageModule::Found.
        let sql_bytes = fresh.read_class_bytes("java/sql/Driver").await?;
        assert_ne!(sql_bytes.len(), 0);
        assert_eq!(fresh.read_class_bytes("java/sql/Driver").await?, sql_bytes);
        assert_eq!(
            fresh.module_name_for_class("java/sql/Driver").as_deref(),
            Some("java.sql")
        );
        assert!(fresh.module_name_for_class("NoPackageClass").is_none());
        // Populate full_index and resolve a fresh package through full_index.
        let _ = fresh.package_index.ensure_full(&fresh.image)?;
        let (_, roots_after_full) = Image::shared_jimage_and_root_modules(image_path)?;
        assert!(roots_after_full.is_some());
        assert_eq!(
            fresh
                .package_index
                .resolve_module(&fresh.image, "java/logging")?
                .as_deref(),
            None
        );
        assert_eq!(
            fresh
                .package_index
                .resolve_module(&fresh.image, "java/util/logging")?
                .as_deref(),
            Some("java.logging")
        );

        // Seed CDS v5 with an owned buffer and spawn background classfile workers.
        Image::clear_cache_for_path(image_path);
        let owned_blob = Arc::new(object_bytes.to_vec());
        let v5_seed = Image::seed_cds_archive_v5(
            image_path,
            vec!["java.base".to_owned()],
            owned_blob,
            vec![(
                "java/lang/Object".to_owned(),
                0,
                object_bytes.len(),
                0,
                vec![0],
            )],
        )?;
        v5_seed.spawn_classfile_workers();
        let v5_image = Image::new(image_path)?;
        assert_eq!(
            v5_image
                .module_name_for_class("java/lang/Object")
                .as_deref(),
            Some("java.base")
        );
        assert_eq!(
            v5_image.read_class_bytes("java/lang/Object").await?,
            object_bytes
        );
        Ok(())
    }

    #[test]
    fn test_parse_jimage_class_entry_and_package_helpers() {
        assert_eq!(
            parse_jimage_class_entry("/java.base/java/lang/Object.class"),
            Some(("java.base", "java/lang", "java/lang/Object"))
        );
        assert_eq!(
            parse_jimage_class_entry("java/lang/Object.class"),
            Some(("", "java/lang", "java/lang/Object"))
        );
        assert_eq!(
            parse_jimage_class_entry("/java.base/module-info.class"),
            None
        );
        assert_eq!(
            parse_jimage_class_entry("/java.base/java/lang/Object.txt"),
            None
        );
        assert!(is_likely_java_base_package("java/lang"));
        assert!(is_likely_java_base_package("jdk/internal/misc"));
        assert!(is_likely_java_base_package("sun/misc"));
        assert!(is_likely_java_base_package("javax/net"));
        assert!(!is_likely_java_base_package("org/xml/sax"));
    }

    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_lines,
        reason = "builds two distinct CDS archives with divergent offsets and module tables and verifies prebuilt classes and bytes"
    )]
    #[tokio::test]
    async fn test_seeding_two_distinct_cds_archives_preserves_bytes_and_modules() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let real_image_path = java_home.join("lib").join("modules");
        if !real_image_path.exists() {
            return Ok(());
        }

        let baseline = Image::new(&real_image_path)?;
        let object_bytes = baseline.read_class_bytes("java/lang/Object").await?;
        let string_bytes = baseline.read_class_bytes("java/lang/String").await?;
        let driver_bytes = baseline.read_class_bytes("java/sql/Driver").await?;

        // Use a dedicated synthetic path so this test cannot fall back to disk and cannot race
        // with other tests sharing `java_home/lib/modules` in `IMAGE_CACHE`.
        let synthetic_path = PathBuf::from("synthetic-two-cds-archives/lib/modules");
        Image::clear_cache_for_path(&synthetic_path);

        // Archive 1: `[Object, String]` with modules = `["java.base"]`.
        let mut blob1 = Vec::with_capacity(object_bytes.len() + string_bytes.len());
        blob1.extend_from_slice(&object_bytes);
        let str_off1 = blob1.len();
        blob1.extend_from_slice(&string_bytes);
        let seed1 = Image::seed_cds_archive_v5(
            &synthetic_path,
            vec!["java.base".to_owned()],
            Arc::new(blob1),
            vec![
                (
                    "java/lang/Object".to_owned(),
                    0,
                    object_bytes.len(),
                    0,
                    vec![],
                ),
                (
                    "java/lang/String".to_owned(),
                    str_off1,
                    string_bytes.len(),
                    0,
                    vec![],
                ),
            ],
        )?;
        // Intentionally drop seed1 without running workers first so `classes` is still empty when
        // Archive 2 seeds and parses from its own `(offset, len)` ranges and module table!
        drop(seed1);

        // Archive 2: different order, different byte offsets, and reversed module indices:
        // modules = `["java.sql", "java.base"]`, entries = `[Driver (mod 0), String (mod 1), Object (mod 1)]`.
        let mut blob2 =
            Vec::with_capacity(driver_bytes.len() + string_bytes.len() + object_bytes.len());
        blob2.extend_from_slice(&driver_bytes);
        let str_off2 = blob2.len();
        blob2.extend_from_slice(&string_bytes);
        let obj_off2 = blob2.len();
        blob2.extend_from_slice(&object_bytes);
        let seed2 = Image::seed_cds_archive_v5(
            &synthetic_path,
            vec!["java.sql".to_owned(), "java.base".to_owned()],
            Arc::new(blob2),
            vec![
                (
                    "java/sql/Driver".to_owned(),
                    0,
                    driver_bytes.len(),
                    0,
                    vec![],
                ),
                (
                    "java/lang/String".to_owned(),
                    str_off2,
                    string_bytes.len(),
                    1,
                    vec![],
                ),
                (
                    "java/lang/Object".to_owned(),
                    obj_off2,
                    object_bytes.len(),
                    1,
                    vec![],
                ),
            ],
        )?;

        // Run `spawn_class_workers` on Archive 2's seed and verify every prebuilt class matches
        // its exact classfile and module name (never Archive 1's offsets or modules).
        let loader = ClassLoader::new("cds-test-boot", crate::ClassPath::from(&[] as &[&str]));
        let prebuilt = Arc::new(DashMap::with_hasher_and_shard_amount(RandomState::new(), 4));
        seed2.spawn_class_workers(&Arc::downgrade(&loader), &prebuilt);

        for _ in 0..200 {
            if prebuilt.len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(
            prebuilt.len(),
            3,
            "expected all 3 classes from Archive 2 to be prebuilt"
        );

        let drv_cls = prebuilt.get("java/sql/Driver").expect("Driver prebuilt");
        assert_eq!(drv_cls.class_file().class_name()?, "java/sql/Driver");
        assert_eq!(drv_cls.module_name()?.as_deref(), Some("java.sql"));

        let str_cls = prebuilt.get("java/lang/String").expect("String prebuilt");
        assert_eq!(str_cls.class_file().class_name()?, "java/lang/String");
        assert_eq!(str_cls.module_name()?.as_deref(), Some("java.base"));

        let obj_cls = prebuilt.get("java/lang/Object").expect("Object prebuilt");
        assert_eq!(obj_cls.class_file().class_name()?, "java/lang/Object");
        assert_eq!(obj_cls.module_name()?.as_deref(), Some("java.base"));

        // Verify Image::new on the path also serves exact bytes and modules from Archive 2.
        let image = Image::new(&synthetic_path)?;
        assert_eq!(
            image.read_class_bytes("java/sql/Driver").await?,
            driver_bytes
        );
        assert_eq!(
            image.read_class_bytes("java/lang/String").await?,
            string_bytes
        );
        assert_eq!(
            image.read_class_bytes("java/lang/Object").await?,
            object_bytes
        );
        assert_eq!(
            image.module_name_for_class("java/sql/Driver").as_deref(),
            Some("java.sql")
        );
        assert_eq!(
            image.module_name_for_class("java/lang/Object").as_deref(),
            Some("java.base")
        );

        Image::clear_cache_for_path(&synthetic_path);
        Ok(())
    }

    #[tokio::test]
    async fn test_image_error_paths_and_empty_package_lookup() -> Result<()> {
        let missing = PathBuf::from("/nonexistent/ristretto_test/lib/modules");
        assert!(Image::new(&missing).is_err());
        assert!(Image::shared_jimage(&missing).is_err());

        // Real image: empty package returns None, second shared_jimage call hits OnceLock cache.
        let (java_home, _version, _loader) = default_class_loader().await?;
        let real_path = java_home.join("lib").join("modules");
        assert!(real_path.exists());
        let real_img = Image::new(&real_path)?;
        assert!(
            real_img
                .module_name_for_class("TopLevelNoPackage")
                .is_none()
        );
        let _ = Image::shared_jimage(&real_path)?;
        let _ = Image::shared_jimage(&real_path)?;
        assert!(
            real_img
                .read_class_bytes("no/such/ClassName")
                .await
                .is_err()
        );
        assert!(real_img.read_class("no/such/ClassName").await.is_err());
        Ok(())
    }
}
