use crate::Error::{ArchiveError, ClassNotFound};
use crate::Result;
use ahash::{AHashMap, RandomState};
use dashmap::DashMap;
use parking_lot::RwLock;
use ristretto_classfile::ClassFile;
use std::ffi::{OsStr, OsString};
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

type ClassCache = DashMap<Box<str>, Arc<ClassFile<'static>>, RandomState>;

/// Pre-indexed `jimage` module names and `(package, module_index)` pairs exported for CDS archives.
pub type CdsPackageIndex = (Vec<String>, Vec<(String, u16)>);

/// Contiguous pre-extracted bootstrap classfile payload loaded from a Class Data Sharing archive.
#[derive(Debug)]
struct CdsClassBlob {
    bytes: Arc<[u8]>,
    entries: AHashMap<Box<str>, (usize, usize)>,
}

impl CdsClassBlob {
    #[inline]
    fn get_bytes(&self, class_name: &str) -> Option<&[u8]> {
        let &(offset, len) = self.entries.get(class_name)?;
        self.bytes.get(offset..offset.checked_add(len)?)
    }
}

#[derive(Clone)]
struct CachedImage {
    image: Arc<ristretto_jimage::Image>,
    packages: Arc<AHashMap<Box<str>, u16>>,
    modules: Arc<[String]>,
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
    image: Arc<ristretto_jimage::Image>,
    packages: Arc<AHashMap<Box<str>, u16>>,
    modules: Arc<[String]>,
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
                packages: cached.packages,
                modules: cached.modules,
                classes: cached.classes,
                cds_blob: cached.cds_blob,
            });
        }

        // Keep the write lock while constructing the entry so concurrent VM startups do not each
        // parse and index the same large runtime image.
        let mut cache = IMAGE_CACHE.write();
        if let Some(cached) = cache.get(path).cloned() {
            return Ok(Self {
                name: path.to_os_string(),
                image: cached.image,
                packages: cached.packages,
                modules: cached.modules,
                classes: cached.classes,
                cds_blob: cached.cds_blob,
            });
        }

        let image = ristretto_jimage::Image::from_file(PathBuf::from(path).as_path())
            .map_err(|error| ArchiveError(error.to_string()))?;
        let (modules, pkg_entries) = image
            .package_modules()
            .map_err(|error| ArchiveError(error.to_string()))?;
        let mut packages =
            AHashMap::with_capacity_and_hasher(pkg_entries.len(), RandomState::new());
        for (package, module_index) in pkg_entries {
            packages.entry(Box::from(package)).or_insert(module_index);
        }

        let cached = CachedImage {
            image: Arc::new(image),
            packages: Arc::new(packages),
            modules: Arc::from(modules),
            classes: Arc::new(DashMap::with_hasher(RandomState::new())),
            cds_blob: None,
        };
        cache.insert(path.to_os_string(), cached.clone());

        Ok(Self {
            name: path.to_os_string(),
            image: cached.image,
            packages: cached.packages,
            modules: cached.modules,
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
    pub fn preload_cds_archive(
        path: &std::path::Path,
        modules: Vec<String>,
        pkg_entries: Vec<(String, u16)>,
        class_blob: Arc<[u8]>,
        class_entries: Vec<(String, usize, usize)>,
    ) -> Result<()> {
        let mut cache = IMAGE_CACHE.write();
        if let Some(existing) = cache.get(path.as_os_str())
            && existing.cds_blob.is_some()
        {
            return Ok(());
        }

        let ordered_names: Vec<Box<str>> = class_entries
            .iter()
            .map(|(name, _, _)| Box::from(name.as_str()))
            .collect();
        let mut entries =
            AHashMap::with_capacity_and_hasher(class_entries.len(), RandomState::new());
        for (name, offset, len) in class_entries {
            entries.insert(Box::from(name), (offset, len));
        }
        let cds_blob = Arc::new(CdsClassBlob {
            bytes: class_blob,
            entries,
        });

        let classes = if let Some(existing) = cache.get_mut(path.as_os_str()) {
            existing.cds_blob = Some(Arc::clone(&cds_blob));
            Arc::clone(&existing.classes)
        } else {
            let image = ristretto_jimage::Image::from_file(path)
                .map_err(|error| ArchiveError(error.to_string()))?;
            let mut packages =
                AHashMap::with_capacity_and_hasher(pkg_entries.len(), RandomState::new());
            for (package, module_index) in pkg_entries {
                packages.entry(Box::from(package)).or_insert(module_index);
            }
            let classes = Arc::new(DashMap::with_capacity_and_hasher(
                ordered_names.len(),
                RandomState::new(),
            ));
            let cached = CachedImage {
                image: Arc::new(image),
                packages: Arc::new(packages),
                modules: Arc::from(modules),
                classes: Arc::clone(&classes),
                cds_blob: Some(Arc::clone(&cds_blob)),
            };
            cache.insert(path.as_os_str().to_os_string(), cached);
            classes
        };
        drop(cache);

        #[cfg(not(target_family = "wasm"))]
        if !ordered_names.is_empty() {
            let workers = std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(1, 4)
                .min(ordered_names.len());
            let chunk_size = ordered_names.len().div_ceil(workers);
            let ordered = Arc::new(ordered_names);
            for worker_id in 0..workers {
                let start = worker_id * chunk_size;
                if start >= ordered.len() {
                    break;
                }
                let end = (start + chunk_size).min(ordered.len());
                let names = Arc::clone(&ordered);
                let blob = Arc::clone(&cds_blob);
                let weak_classes = Arc::downgrade(&classes);
                let _ = std::thread::Builder::new()
                    .name(format!("ristretto-cds-{worker_id}"))
                    .spawn(move || {
                        let Some(slice) = names.get(start..end) else {
                            return;
                        };
                        for name in slice {
                            let Some(classes) = weak_classes.upgrade() else {
                                return;
                            };
                            if classes.contains_key(name.as_ref()) {
                                continue;
                            }
                            if let Some(raw) = blob.get_bytes(name.as_ref())
                                && let Ok(cf) = ClassFile::from_bytes(raw)
                            {
                                classes.entry(name.clone()).or_insert_with(|| Arc::new(cf));
                            }
                        }
                    });
            }
        }

        #[cfg(target_family = "wasm")]
        let _ = (ordered_names, classes);

        Ok(())
    }

    /// Exports the cached `(modules, packages)` index for `path` (opening the `jimage` if not
    /// already cached) for writing into a Class Data Sharing archive.
    ///
    /// # Errors
    ///
    /// Returns an error if the `jimage` file cannot be opened.
    pub fn export_cds_index(path: &std::path::Path) -> Result<CdsPackageIndex> {
        let img = Self::new(path)?;
        let modules = img.modules.to_vec();
        let mut packages: Vec<(String, u16)> = img
            .packages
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
        if let Some(cached) = IMAGE_CACHE.read().get(path.as_os_str()) {
            return Ok(Arc::clone(&cached.image));
        }
        Ok(Self::new(path)?.image)
    }

    /// Get the name of the image.
    #[must_use]
    pub fn name(&self) -> &OsString {
        &self.name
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
        let (package, _class_name) = name.rsplit_once('/').unwrap_or(("", name));

        let Some(&module_index) = self.packages.get(package) else {
            return Err(ClassNotFound(name.to_string()));
        };
        let module = self
            .modules
            .get(module_index as usize)
            .ok_or_else(|| ClassNotFound(name.to_string()))?;

        let capacity = module.len() + name.len() + 8;
        let mut full_name = String::with_capacity(capacity);
        full_name.push('/');
        full_name.push_str(module);
        full_name.push('/');
        full_name.push_str(name);
        full_name.push_str(".class");

        let resource = self
            .image
            .get_resource(&full_name)
            .map_err(|error| ArchiveError(error.to_string()))?;
        Ok(resource.data().to_vec())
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

        let (package, _class_name) = name.rsplit_once('/').unwrap_or(("", name));

        let Some(&module_index) = self.packages.get(package) else {
            return Err(ClassNotFound(name.to_string()));
        };
        let module = self
            .modules
            .get(module_index as usize)
            .ok_or_else(|| ClassNotFound(name.to_string()))?;

        // Construct the full resource name: /<module>/<name>.class
        let capacity = module.len() + name.len() + 8;
        let mut full_name = String::with_capacity(capacity);
        full_name.push('/');
        full_name.push_str(module);
        full_name.push('/');
        full_name.push_str(name);
        full_name.push_str(".class");

        let resource = self
            .image
            .get_resource(&full_name)
            .map_err(|error| ArchiveError(error.to_string()))?;

        let class_file = Arc::new(ClassFile::from_bytes(resource.data())?);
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

        let Ok(resource) = self.image.get_resource(&full_name) else {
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
            packages: Arc::clone(&self.packages),
            modules: Arc::clone(&self.modules),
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
        if image_path.exists() {
            let image = Image::new(&image_path)?;
            assert_eq!(image.name(), image_path.as_os_str());
            let cached_image = Image::new(&image_path)?;
            assert!(Arc::ptr_eq(&image.image, &cached_image.image));
            assert!(Arc::ptr_eq(&image.packages, &cached_image.packages));
            assert!(Arc::ptr_eq(&image.modules, &cached_image.modules));
            assert!(Arc::ptr_eq(&image.classes, &cached_image.classes));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_read_class() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
            let image = Image::new(&image_path)?;
            let class_file = image.read_class("java/lang/Object").await?;
            assert_eq!("java/lang/Object", class_file.class_name()?);
            assert!(image.classes.contains_key("java/lang/Object"));
            let cached_class_file = image.read_class("java/lang/Object").await?;
            assert_eq!(class_file, cached_class_file);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_class_names() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
            let image = Image::new(&image_path)?;
            let class_names = image.class_names().await?;
            assert!(class_names.contains(&"java/lang/Object".to_string()));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_read_inner_class() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
            let image = Image::new(&image_path)?;
            let class_file = image.read_class("java/io/ObjectInputFilter$Config").await?;
            assert_eq!("java/io/ObjectInputFilter$Config", class_file.class_name()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_read_resource() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if image_path.exists() {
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
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_cds_preload_export_and_blob_read() -> Result<()> {
        let (java_home, _java_version, _class_loader) = default_class_loader().await?;
        let image_path = java_home.join("lib").join("modules");
        if !image_path.exists() {
            return Ok(());
        }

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
        Ok(())
    }
}
