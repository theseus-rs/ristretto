//! `OpenJDK`-compatible `JImage` (`lib/modules`) writer.
//!
//! Produces binary `JImage` version `1.0` files readable by both `ristretto_jimage::Image` and
//! `OpenJDK` `jimage` / `java` runtimes:
//!
//! - Header (`0xCAFEDADA` magic, version `1.0`, resource count, table length, locations/strings sizes)
//! - Minimal perfect hash redirect table & attribute offset table (`PerfectHashBuilder`)
//! - Compact `ImageLocation` attribute records
//! - Deduplicated MUTF-8 string table (with `""` at offset `0` and `"class"` at offset `1`)
//! - Optional `OpenJDK` `zip` resource compression (`0xCAFEFAFA` `CompressedResourceHeader` + zlib)
//! - Automatic `/modules` and `/packages` directory tree metadata resources

use crate::attribute::Attributes;
use crate::compression::{Compression, ZIP_DECOMPRESSOR_NAME, compress_zip_resource};
use crate::header::Header;
use crate::index::{HASH_MULTIPLIER, hash_str, mutf8_encode};
use crate::{Endian, Error, Result};
use byteorder::{BigEndian, ByteOrder, LittleEndian};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Maximum seed retries per bucket before growing the perfect hash table, matching `OpenJDK`
/// `PerfectHashBuilder.RETRY_LIMIT`.
const PERFECT_HASH_RETRY_LIMIT: usize = 1000;

/// A resource entry to be written into a `JImage` via [`ImageWriter`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEntry {
    path: String,
    data: Vec<u8>,
    compression: Option<Compression>,
}

impl ResourceEntry {
    /// Creates a new resource entry with a canonical `JImage` path (e.g.
    /// `"/java.base/java/lang/Object.class"`) and raw uncompressed bytes.
    #[must_use]
    pub fn new(path: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            data: data.into(),
            compression: None,
        }
    }

    /// Overrides the image-wide compression strategy for this individual resource.
    #[must_use]
    pub fn with_compression(mut self, compression: Compression) -> Self {
        self.compression = Some(compression);
        self
    }

    /// Returns the full `JImage` path of this resource.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the uncompressed bytes of this resource.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Returns the optional per-entry compression override.
    #[must_use]
    pub fn compression(&self) -> Option<Compression> {
        self.compression
    }
}

/// Builder and writer for `OpenJDK`-compatible `JImage` (`lib/modules`) files.
///
/// # Examples
///
/// ```rust
/// use ristretto_jimage::{Compression, Endian, Image, ImageWriter};
///
/// fn main() -> ristretto_jimage::Result<()> {
///     let mut writer = ImageWriter::new()
///         .endian(Endian::Little)
///         .compression(Compression::ZIP_DEFAULT);
///     writer.add_resource("/demo.mod/hello/Greeting.txt", b"Hello, JImage!".to_vec())?;
///     let bytes = writer.to_bytes()?;
///
///     let image = Image::from_bytes(bytes)?;
///     let resource = image.get_resource("/demo.mod/hello/Greeting.txt")?;
///     assert_eq!(resource.data(), b"Hello, JImage!");
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct ImageWriter {
    endian: Endian,
    compression: Compression,
    include_tree_resources: bool,
    entries: Vec<ResourceEntry>,
    seen_paths: HashSet<String>,
}

/// Type alias for [`ImageWriter`] for callers that prefer builder naming.
pub type ImageBuilder = ImageWriter;

impl Default for ImageWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageWriter {
    /// Creates a new `ImageWriter` configured with the host native byte order, no compression,
    /// and automatic `/modules` & `/packages` metadata tree generation enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            endian: Endian::native(),
            compression: Compression::None,
            include_tree_resources: true,
            entries: Vec::new(),
            seen_paths: HashSet::new(),
        }
    }

    /// Sets the target byte order ([`Endian::Little`] or [`Endian::Big`]).
    #[must_use]
    pub fn endian(mut self, endian: Endian) -> Self {
        self.endian = endian;
        self
    }

    /// Sets the target byte order in place.
    pub fn set_endian(&mut self, endian: Endian) -> &mut Self {
        self.endian = endian;
        self
    }

    /// Sets the default [`Compression`] strategy for added resources.
    #[must_use]
    pub fn compression(mut self, compression: Compression) -> Self {
        self.compression = compression;
        self
    }

    /// Sets the default [`Compression`] strategy in place.
    pub fn set_compression(&mut self, compression: Compression) -> &mut Self {
        self.compression = compression;
        self
    }

    /// Controls whether `/modules` and `/packages` directory tree metadata resources are
    /// automatically synthesized (default: `true`, required by `OpenJDK` `java` and `jrt:` FS).
    #[must_use]
    pub fn include_tree_resources(mut self, include: bool) -> Self {
        self.include_tree_resources = include;
        self
    }

    /// Returns the configured byte order.
    #[must_use]
    pub fn current_endian(&self) -> Endian {
        self.endian
    }

    /// Returns the configured default compression mode.
    #[must_use]
    pub fn current_compression(&self) -> Compression {
        self.compression
    }

    /// Returns the number of user resources added so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no user resources have been added yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds a resource at `path` (e.g. `"/java.base/java/lang/Object.class"`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidResourcePath`] if `path` is not a valid `/<module>/<name>` path or
    /// [`Error::DuplicateResource`] if `path` has already been added.
    pub fn add_resource(
        &mut self,
        path: impl Into<String>,
        data: impl Into<Vec<u8>>,
    ) -> Result<&mut Self> {
        self.add_entry(ResourceEntry::new(path, data))
    }

    /// Adds a [`ResourceEntry`] to the image.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidResourcePath`], [`Error::DuplicateResource`], or
    /// [`Error::InvalidCompressionLevel`] if the entry is invalid.
    pub fn add_entry(&mut self, entry: ResourceEntry) -> Result<&mut Self> {
        validate_resource_path(&entry.path)?;
        if let Some(compression) = entry.compression {
            compression.validate()?;
        }
        if !self.seen_paths.insert(entry.path.clone()) {
            return Err(Error::DuplicateResource(entry.path));
        }
        self.entries.push(entry);
        Ok(self)
    }

    /// Builds the complete `JImage` file in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if compression fails, a configuration value is invalid, or table sizes
    /// exceed 32-bit `JImage` format limits.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.write_to(&mut out)?;
        Ok(out)
    }

    /// Builds and writes the complete `JImage` file to `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if creating or writing the file fails, or if building the image fails.
    pub fn write_to_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        self.write_to(&mut writer)?;
        writer.flush()?;
        Ok(())
    }

    /// Builds and writes the complete `JImage` file to any [`Write`] sink.
    ///
    /// # Errors
    ///
    /// Returns an error if building or writing the image fails.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        match self.endian {
            Endian::Little => self.write_with_endian::<LittleEndian, W>(writer),
            Endian::Big => self.write_with_endian::<BigEndian, W>(writer),
        }
    }

    fn write_with_endian<T: ByteOrder, W: Write>(&self, writer: &mut W) -> Result<()> {
        self.compression.validate()?;

        let mut strings = StringsWriter::new();
        let mut locations: Vec<LocationRecord> = Vec::with_capacity(self.entries.len());
        let mut data_blobs: Vec<Vec<u8>> = Vec::with_capacity(self.entries.len());
        let mut resource_paths: Vec<String> = Vec::with_capacity(self.entries.len());
        let mut data_offset: usize = 0;

        for entry in &self.entries {
            let effective_compression = entry.compression.unwrap_or(self.compression);
            effective_compression.validate()?;

            let (stored_bytes, compressed_size, uncompressed_size) = match effective_compression {
                Compression::None => (entry.data.clone(), 0usize, entry.data.len()),
                Compression::Zip(level) => {
                    let zip_offset = strings.add(ZIP_DECOMPRESSOR_NAME)?;
                    let compressed =
                        compress_zip_resource(&entry.data, level, self.endian, zip_offset)?;
                    let c_len = compressed.len();
                    (compressed, c_len, entry.data.len())
                }
            };

            let record = LocationRecord::new(
                &entry.path,
                &mut strings,
                data_offset,
                compressed_size,
                uncompressed_size,
            )?;
            locations.push(record);
            resource_paths.push(entry.path.clone());
            let Some(next_data_offset) = data_offset.checked_add(stored_bytes.len()) else {
                return Err(Error::InvalidIndex(data_offset));
            };
            data_offset = next_data_offset;
            data_blobs.push(stored_bytes);
        }

        let tree = if self.include_tree_resources {
            let tree = ResourceTree::build(&resource_paths);
            tree.add_locations(&mut data_offset, &mut strings, &mut locations)?;
            Some(tree)
        } else {
            None
        };

        // Construct minimal perfect hash table over all locations.
        let (redirects, order) = build_perfect_hash(&locations)?;
        let table_length = redirects.len();

        // Encode locations table (offset 0 is a 0x00 sentinel byte for empty hash slots).
        let mut locations_bytes = Vec::with_capacity(locations.len() * 16 + 4);
        locations_bytes.push(0);
        let mut attribute_offsets = vec![0u32; table_length];
        let mut path_to_location_offset: HashMap<String, u32> =
            HashMap::with_capacity(locations.len());

        for (slot, maybe_idx) in order.iter().enumerate() {
            if let Some(&loc_idx) = maybe_idx.as_ref() {
                let Some(loc) = locations.get(loc_idx) else {
                    return Err(Error::InvalidIndex(loc_idx));
                };
                let loc_offset = u32::try_from(locations_bytes.len())?;
                if let Some(cell) = attribute_offsets.get_mut(slot) {
                    *cell = loc_offset;
                }
                locations_bytes.extend_from_slice(&loc.attributes.to_bytes());
                path_to_location_offset.insert(loc.full_name.clone(), loc_offset);
            }
        }
        align_to_4(&mut locations_bytes);

        let tree_blobs = if let Some(tree) = &tree {
            tree.compute_content::<T>(&path_to_location_offset, &strings)?
        } else {
            Vec::new()
        };

        let mut strings_bytes = strings.into_bytes();
        align_to_4(&mut strings_bytes);

        let header = Header::new(
            locations.len(),
            table_length,
            locations_bytes.len(),
            strings_bytes.len(),
        );
        let header_bytes = header.to_bytes::<T>()?;
        writer.write_all(&header_bytes)?;

        let mut word = [0u8; 4];
        for redirect in &redirects {
            T::write_i32(&mut word, *redirect);
            writer.write_all(&word)?;
        }
        for attr_offset in &attribute_offsets {
            T::write_u32(&mut word, *attr_offset);
            writer.write_all(&word)?;
        }
        writer.write_all(&locations_bytes)?;
        writer.write_all(&strings_bytes)?;

        for blob in &data_blobs {
            writer.write_all(blob)?;
        }
        for blob in &tree_blobs {
            writer.write_all(blob)?;
        }

        Ok(())
    }
}

fn align_to_4(buf: &mut Vec<u8>) {
    let rem = buf.len() & 3;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
}

fn validate_resource_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(Error::InvalidResourcePath(path.to_string()));
    }
    let Some(rest) = path.strip_prefix('/') else {
        return Err(Error::InvalidResourcePath(path.to_string()));
    };
    let Some((module, inner)) = rest.split_once('/') else {
        return Err(Error::InvalidResourcePath(path.to_string()));
    };
    if module.is_empty() || inner.is_empty() || inner.split('/').any(str::is_empty) {
        return Err(Error::InvalidResourcePath(path.to_string()));
    }
    Ok(())
}

/// Deduplicated MUTF-8 string table writer matching `OpenJDK` `ImageStringsWriter`.
struct StringsWriter {
    offsets: HashMap<String, u32>,
    bytes: Vec<u8>,
}

impl StringsWriter {
    fn new() -> Self {
        let mut writer = Self {
            offsets: HashMap::new(),
            bytes: Vec::with_capacity(1024),
        };
        // OpenJDK invariant: "" at offset 0, "class" at offset 1.
        let _ = writer.add_raw("");
        let _ = writer.add_raw("class");
        writer
    }

    fn add_raw(&mut self, value: &str) -> u32 {
        #[expect(clippy::cast_possible_truncation)]
        let offset = self.bytes.len() as u32;
        self.bytes.extend_from_slice(&mutf8_encode(value));
        self.bytes.push(0);
        self.offsets.insert(value.to_string(), offset);
        offset
    }

    fn add(&mut self, value: &str) -> Result<u32> {
        if let Some(&offset) = self.offsets.get(value) {
            return Ok(offset);
        }
        let offset = u32::try_from(self.bytes.len())?;
        self.bytes.extend_from_slice(&mutf8_encode(value));
        self.bytes.push(0);
        self.offsets.insert(value.to_string(), offset);
        Ok(offset)
    }

    fn find(&self, value: &str) -> Option<u32> {
        self.offsets.get(value).copied()
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Location metadata ready to be hashed and encoded.
struct LocationRecord {
    full_name: String,
    attributes: Attributes,
}

impl LocationRecord {
    fn new(
        full_name: &str,
        strings: &mut StringsWriter,
        offset: usize,
        compressed_size: usize,
        uncompressed_size: usize,
    ) -> Result<Self> {
        let (module, parent, base, extension) = split_location_path(full_name);
        let module_off = usize::try_from(strings.add(module)?)?;
        let parent_off = usize::try_from(strings.add(parent)?)?;
        let base_off = usize::try_from(strings.add(base)?)?;
        let extension_off = usize::try_from(strings.add(extension)?)?;
        let attributes = Attributes::new(
            module_off,
            parent_off,
            base_off,
            extension_off,
            offset,
            compressed_size,
            uncompressed_size,
        );
        Ok(Self {
            full_name: full_name.to_string(),
            attributes,
        })
    }
}

/// Splits a `JImage` full path into `(module, parent, base, extension)` matching `OpenJDK`
/// `ImageLocationWriter.newLocation`.
fn split_location_path(full_name: &str) -> (&str, &str, &str, &str) {
    if let Some(rest) = full_name.strip_prefix("/modules/") {
        return ("modules", "", rest, "");
    }
    if let Some(rest) = full_name.strip_prefix("/packages/") {
        return ("packages", "", rest, "");
    }

    let (module, remainder) = if let Some(after_leading) = full_name.strip_prefix('/')
        && let Some((m, rest)) = after_leading.split_once('/')
    {
        (m, rest)
    } else {
        ("", full_name)
    };

    let (parent, file_name) = match remainder.rsplit_once('/') {
        Some((p, f)) if !p.is_empty() => (p, f),
        _ => ("", remainder),
    };

    let (base, extension) = match file_name.rsplit_once('.') {
        Some((b, e)) => (b, e),
        None => (file_name, ""),
    };

    (module, parent, base, extension)
}

/// Builds an `OpenJDK`-compatible minimal perfect hash table matching
/// `jdk.tools.jlink.internal.PerfectHashBuilder`.
fn build_perfect_hash(locations: &[LocationRecord]) -> Result<(Vec<i32>, Vec<Option<usize>>)> {
    let count = locations.len();
    if count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }

    let base_hashes: Vec<u32> = locations
        .iter()
        .map(|loc| hash_str(&loc.full_name, HASH_MULTIPLIER))
        .collect();

    let mut table_len = count;
    loop {
        let mut redirect = vec![0i32; table_len];
        let mut order: Vec<Option<usize>> = vec![None; table_len];
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); table_len];

        for (idx, &hash) in base_hashes.iter().enumerate() {
            let bucket_idx = usize::try_from(hash)? % table_len;
            if let Some(bucket) = buckets.get_mut(bucket_idx) {
                bucket.push(idx);
            }
        }

        // Collect non-empty buckets and sort largest first (matching OpenJDK Bucket.compareTo).
        let mut non_empty: Vec<(usize, Vec<usize>)> = buckets
            .into_iter()
            .enumerate()
            .filter(|(_, items)| !items.is_empty())
            .collect();
        non_empty.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        let mut redo = false;
        let mut free_cursor = 0usize;

        for (bucket_idx, items) in non_empty {
            if items.len() > 1 {
                if !place_collided_bucket(
                    locations,
                    bucket_idx,
                    &items,
                    table_len,
                    &mut redirect,
                    &mut order,
                )? {
                    redo = true;
                    break;
                }
            } else if let Some(&entry_idx) = items.first() {
                while free_cursor < table_len && order.get(free_cursor).and_then(|v| *v).is_some() {
                    free_cursor += 1;
                }
                if free_cursor >= table_len {
                    redo = true;
                    break;
                }
                if let Some(slot) = order.get_mut(free_cursor) {
                    *slot = Some(entry_idx);
                }
                if let Some(cell) = redirect.get_mut(bucket_idx) {
                    *cell = -1 - i32::try_from(free_cursor)?;
                }
                free_cursor += 1;
            }
        }

        if !redo {
            return Ok((redirect, order));
        }
        table_len = (table_len + 1) | 1;
    }
}

fn place_collided_bucket(
    locations: &[LocationRecord],
    bucket_idx: usize,
    items: &[usize],
    table_len: usize,
    redirect: &mut [i32],
    order: &mut [Option<usize>],
) -> Result<bool> {
    let mut placed: Vec<usize> = Vec::with_capacity(items.len());
    #[expect(clippy::cast_possible_wrap)]
    let mut seed = (HASH_MULTIPLIER as i32).wrapping_add(1);
    let mut retries = 0usize;

    loop {
        let mut collided = false;
        for &entry_idx in items {
            let Some(loc) = locations.get(entry_idx) else {
                return Err(Error::InvalidIndex(entry_idx));
            };
            let seed_u32 = u32::try_from(seed)?;
            let slot = usize::try_from(hash_str(&loc.full_name, seed_u32))? % table_len;
            if order.get(slot).and_then(|v| *v).is_some() {
                collided = true;
                break;
            }
            if let Some(cell) = order.get_mut(slot) {
                *cell = Some(entry_idx);
            }
            placed.push(slot);
        }

        if !collided {
            if let Some(cell) = redirect.get_mut(bucket_idx) {
                *cell = seed;
            }
            return Ok(true);
        }

        // Roll back placements from failed seed attempt.
        for slot in placed.drain(..) {
            if let Some(cell) = order.get_mut(slot) {
                *cell = None;
            }
        }

        retries += 1;
        if retries > PERFECT_HASH_RETRY_LIMIT {
            return Ok(false);
        }
        seed = seed.wrapping_add(1);
        if seed <= 0 {
            seed = 1;
        }
    }
}

/// Tree representation of `/modules/...` and `/packages/...` metadata matching `OpenJDK`
/// `jdk.tools.jlink.internal.ImageResourcesTree`.
struct ResourceTree {
    modules: TreeNode,
    packages: TreeNode,
}

enum TreeNode {
    Directory {
        path: String,
        children: BTreeMap<String, Self>,
    },
    Resource {
        resource_path: String,
    },
    Package {
        path: String,
        /// Maps module name -> `is_empty` (`false` if the module directly contains resources in
        /// this package, `true` if it only contains subpackages).
        references: BTreeMap<String, bool>,
    },
}

impl ResourceTree {
    fn build(paths: &[String]) -> Self {
        let mut sorted_paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        sorted_paths.sort_unstable();

        let mut modules_root = TreeNode::Directory {
            path: "/modules".to_string(),
            children: BTreeMap::new(),
        };
        let mut module_to_non_empty_pkgs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut pkg_to_modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for path in sorted_paths {
            let Some(trimmed) = path.strip_prefix('/') else {
                continue;
            };
            let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
            if segments.len() < 2 {
                continue;
            }
            let Some(&module_name) = segments.first() else {
                continue;
            };

            // Track intermediate directories (packages) and final leaf resource.
            if let Some((&leaf_name, dir_segments)) = segments.split_last() {
                // Ensure module directory and package subdirectories exist under `/modules`.
                let mut current = &mut modules_root;
                let mut current_path = String::from("/modules");

                for (depth, &seg) in dir_segments.iter().enumerate() {
                    current_path.push('/');
                    current_path.push_str(seg);

                    if depth >= 1 {
                        // Package path relative to `/modules/<module>/`
                        let pkg = dir_segments
                            .get(1..=depth)
                            .map_or_default(|parts| parts.join("."));
                        if !pkg.is_empty() && !pkg.starts_with("META-INF") {
                            pkg_to_modules
                                .entry(pkg)
                                .or_default()
                                .insert(module_name.to_string());
                        }
                    }

                    if let TreeNode::Directory { children, .. } = current {
                        let next_path = current_path.clone();
                        current = children.entry(seg.to_string()).or_insert_with(|| {
                            TreeNode::Directory {
                                path: next_path,
                                children: BTreeMap::new(),
                            }
                        });
                    }
                }

                // Record leaf resource and mark its direct parent package as non-empty.
                if let TreeNode::Directory { children, .. } = current {
                    children
                        .entry(leaf_name.to_string())
                        .or_insert_with(|| TreeNode::Resource {
                            resource_path: path.to_string(),
                        });
                }

                if dir_segments.len() >= 2 {
                    let pkg = dir_segments
                        .get(1..)
                        .map_or_default(|parts| parts.join("."));
                    if !pkg.is_empty() && !pkg.starts_with("META-INF") {
                        module_to_non_empty_pkgs
                            .entry(module_name.to_string())
                            .or_default()
                            .insert(pkg);
                    }
                }
            }
        }

        let packages_root = build_packages_root(module_to_non_empty_pkgs, pkg_to_modules);

        Self {
            modules: modules_root,
            packages: packages_root,
        }
    }

    fn add_locations(
        &self,
        offset: &mut usize,
        strings: &mut StringsWriter,
        locations: &mut Vec<LocationRecord>,
    ) -> Result<()> {
        // Post-order DFS under root: "modules" precedes "packages" alphabetically.
        add_node_locations(&self.modules, offset, strings, locations)?;
        add_node_locations(&self.packages, offset, strings, locations)?;
        Ok(())
    }

    fn compute_content<T: ByteOrder>(
        &self,
        path_to_location_offset: &HashMap<String, u32>,
        strings: &StringsWriter,
    ) -> Result<Vec<Vec<u8>>> {
        let mut blobs = Vec::new();
        let _ =
            compute_node_content::<T>(&self.modules, path_to_location_offset, strings, &mut blobs)?;
        let _ = compute_node_content::<T>(
            &self.packages,
            path_to_location_offset,
            strings,
            &mut blobs,
        )?;
        Ok(blobs)
    }
}

fn build_packages_root(
    module_to_non_empty_pkgs: BTreeMap<String, BTreeSet<String>>,
    pkg_to_modules: BTreeMap<String, BTreeSet<String>>,
) -> TreeNode {
    let mut package_children: BTreeMap<String, TreeNode> = BTreeMap::new();

    for (module_name, pkgs) in module_to_non_empty_pkgs {
        for pkg in pkgs {
            let entry = package_children
                .entry(pkg.clone())
                .or_insert_with(|| TreeNode::Package {
                    path: format!("/packages/{pkg}"),
                    references: BTreeMap::new(),
                });
            if let TreeNode::Package { references, .. } = entry {
                references.insert(module_name.clone(), false);
            }
        }
    }

    for (pkg, modules_set) in pkg_to_modules {
        let entry = package_children
            .entry(pkg.clone())
            .or_insert_with(|| TreeNode::Package {
                path: format!("/packages/{pkg}"),
                references: BTreeMap::new(),
            });
        if let TreeNode::Package { references, .. } = entry {
            for module_name in modules_set {
                // Preserve `is_empty = false` if already marked non-empty.
                references.entry(module_name).or_insert(true);
            }
        }
    }

    TreeNode::Directory {
        path: "/packages".to_string(),
        children: package_children,
    }
}

fn add_node_locations(
    node: &TreeNode,
    offset: &mut usize,
    strings: &mut StringsWriter,
    locations: &mut Vec<LocationRecord>,
) -> Result<()> {
    match node {
        TreeNode::Package { path, references } => {
            for module_name in references.keys() {
                let _ = strings.add(module_name)?;
            }
            let size = references.len() * 8;
            locations.push(LocationRecord::new(path, strings, *offset, 0, size)?);
            let Some(next_offset) = offset.checked_add(size) else {
                return Err(Error::InvalidIndex(*offset));
            };
            *offset = next_offset;
        }
        TreeNode::Directory { path, children } => {
            for child in children.values() {
                add_node_locations(child, offset, strings, locations)?;
            }
            let size = children.len() * 4;
            locations.push(LocationRecord::new(path, strings, *offset, 0, size)?);
            let Some(next_offset) = offset.checked_add(size) else {
                return Err(Error::InvalidIndex(*offset));
            };
            *offset = next_offset;
        }
        TreeNode::Resource { .. } => {}
    }
    Ok(())
}

fn compute_node_content<T: ByteOrder>(
    node: &TreeNode,
    path_to_location_offset: &HashMap<String, u32>,
    strings: &StringsWriter,
    blobs: &mut Vec<Vec<u8>>,
) -> Result<u32> {
    match node {
        TreeNode::Package { path, references } => {
            let mut bytes = Vec::with_capacity(references.len() * 8);
            let mut word = [0u8; 4];
            for (module_name, &is_empty) in references {
                T::write_u32(&mut word, u32::from(is_empty));
                bytes.extend_from_slice(&word);
                let str_off = strings.find(module_name).unwrap_or(0);
                T::write_u32(&mut word, str_off);
                bytes.extend_from_slice(&word);
            }
            blobs.push(bytes);
            Ok(path_to_location_offset.get(path).copied().unwrap_or(0))
        }
        TreeNode::Directory { path, children } => {
            let mut child_offsets = Vec::with_capacity(children.len());
            for child in children.values() {
                let child_off =
                    compute_node_content::<T>(child, path_to_location_offset, strings, blobs)?;
                child_offsets.push(child_off);
            }
            if !child_offsets.is_empty() {
                let mut bytes = Vec::with_capacity(child_offsets.len() * 4);
                let mut word = [0u8; 4];
                for child_off in child_offsets {
                    T::write_u32(&mut word, child_off);
                    bytes.extend_from_slice(&word);
                }
                blobs.push(bytes);
            }
            Ok(path_to_location_offset.get(path).copied().unwrap_or(0))
        }
        TreeNode::Resource { resource_path } => Ok(path_to_location_offset
            .get(resource_path)
            .copied()
            .unwrap_or(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Image;

    #[test]
    fn test_split_location_path() {
        assert_eq!(
            split_location_path("/java.base/java/lang/Object.class"),
            ("java.base", "java/lang", "Object", "class")
        );
        assert_eq!(
            split_location_path("/java.base/module-info.class"),
            ("java.base", "", "module-info", "class")
        );
        assert_eq!(
            split_location_path("/java.base/README"),
            ("java.base", "", "README", "")
        );
        assert_eq!(
            split_location_path("/modules/java.base/java/lang"),
            ("modules", "", "java.base/java/lang", "")
        );
        assert_eq!(
            split_location_path("/packages/java.lang"),
            ("packages", "", "java.lang", "")
        );
        assert_eq!(split_location_path("/modules"), ("", "", "/modules", ""));
        assert_eq!(split_location_path("/packages"), ("", "", "/packages", ""));
    }

    #[test]
    fn test_writer_little_and_big_endian_round_trip() -> Result<()> {
        for endian in [Endian::Little, Endian::Big] {
            for compression in [Compression::None, Compression::zip(6)?] {
                let mut writer = ImageWriter::new().endian(endian).compression(compression);
                assert!(writer.is_empty());
                writer.add_resource("/mod.a/module-info.class", b"mod-a-info".to_vec())?;
                writer.add_resource(
                    "/mod.a/com/example/Alpha.class",
                    b"alpha-class-payload-repeated-".repeat(20),
                )?;
                writer.add_resource(
                    "/mod.a/com/example/sub/Beta.class",
                    b"beta-class-payload-repeated-".repeat(20),
                )?;
                writer.add_resource("/mod.b/META-INF/services/Foo", b"impl.Foo".to_vec())?;
                writer.add_resource("/mod.b/README", b"hello".to_vec())?;
                assert_eq!(writer.len(), 5);

                let bytes = writer.to_bytes()?;
                let image = Image::from_bytes(bytes)?;
                assert_eq!(image.endian(), endian);

                let alpha = image.get_resource("/mod.a/com/example/Alpha.class")?;
                assert_eq!(alpha.data(), b"alpha-class-payload-repeated-".repeat(20));
                assert_eq!(alpha.module(), "mod.a");
                assert_eq!(alpha.parent(), "com/example");
                assert_eq!(alpha.base(), "Alpha");
                assert_eq!(alpha.extension(), "class");
                if matches!(compression, Compression::Zip(_)) {
                    assert!(alpha.compressed_size() > 0);
                } else {
                    assert_eq!(alpha.compressed_size(), 0);
                }

                let readme = image.get_resource("/mod.b/README")?;
                assert_eq!(readme.data(), b"hello");

                // Tree info resources must exist and be readable.
                let modules_dir = image.get_resource("/modules")?;
                assert_eq!(modules_dir.data().len(), 8); // 2 modules * 4 bytes
                let mod_a_dir = image.get_resource("/modules/mod.a")?;
                assert_eq!(mod_a_dir.data().len(), 8); // "com" + "module-info.class"
                let pkg_com = image.get_resource("/packages/com")?;
                assert_eq!(pkg_com.data().len(), 8); // 1 module ref (empty=1)
                let pkg_example = image.get_resource("/packages/com.example")?;
                assert_eq!(pkg_example.data().len(), 8); // 1 module ref (empty=0)
                // META-INF must NOT be added under /packages
                assert!(image.get_resource("/packages/META-INF").is_err());

                assert_eq!(image.module_names()?, BTreeSet::from(["mod.a".to_string()]));
            }
        }
        Ok(())
    }

    #[test]
    fn test_writer_many_resources_perfect_hash() -> Result<()> {
        let mut writer = ImageWriter::new().endian(Endian::Little);
        for i in 0..500 {
            let path = format!("/stress.mod/pkg/sub{}/Class{i}.class", i % 17);
            writer.add_resource(path, format!("payload-{i}").into_bytes())?;
        }
        let bytes = writer.to_bytes()?;
        let image = Image::from_bytes(bytes)?;
        for i in 0..500 {
            let path = format!("/stress.mod/pkg/sub{}/Class{i}.class", i % 17);
            let res = image.get_resource(&path)?;
            assert_eq!(res.data(), format!("payload-{i}").as_bytes());
        }
        Ok(())
    }

    #[test]
    fn test_writer_validation_errors() -> Result<()> {
        let mut writer = ImageWriter::new();
        assert!(matches!(
            writer.add_resource("no/leading/slash", vec![]),
            Err(Error::InvalidResourcePath(_))
        ));
        assert!(matches!(
            writer.add_resource("/onlymodule", vec![]),
            Err(Error::InvalidResourcePath(_))
        ));
        assert!(matches!(
            writer.add_resource("/mod//double.class", vec![]),
            Err(Error::InvalidResourcePath(_))
        ));
        assert!(matches!(
            writer.add_resource("/mod/nul\0byte", vec![]),
            Err(Error::InvalidResourcePath(_))
        ));

        writer.add_resource("/mod/A.class", vec![1])?;
        assert!(matches!(
            writer.add_resource("/mod/A.class", vec![2]),
            Err(Error::DuplicateResource(_))
        ));
        Ok(())
    }

    #[test]
    fn test_writer_empty_image() -> Result<()> {
        let bytes = ImageWriter::new()
            .include_tree_resources(false)
            .to_bytes()?;
        let image = Image::from_bytes(bytes)?;
        assert_eq!(image.iter().count(), 0);
        assert!(image.get_resource("/java.base/Missing.class").is_err());

        let bytes_with_tree = ImageWriter::new().include_tree_resources(true).to_bytes()?;
        let image_with_tree = Image::from_bytes(bytes_with_tree)?;
        assert!(image_with_tree.get_resource("/modules").is_ok());
        assert!(image_with_tree.get_resource("/packages").is_ok());
        Ok(())
    }

    #[test]
    fn test_resource_entry_and_writer_accessors_and_errors() {
        let entry = ResourceEntry::new("/demo.mod/pkg/A.class", b"abc".to_vec())
            .with_compression(Compression::ZIP_DEFAULT);
        assert_eq!(entry.path(), "/demo.mod/pkg/A.class");
        assert_eq!(entry.data(), b"abc");
        assert_eq!(entry.compression(), Some(Compression::ZIP_DEFAULT));
        assert_eq!(entry.clone(), entry);
        assert_ne!(format!("{entry:?}"), "");

        let mut writer = ImageWriter::default();
        assert_eq!(writer.current_endian(), Endian::native());
        assert_eq!(writer.current_compression(), Compression::None);
        writer
            .set_endian(Endian::Big)
            .set_compression(Compression::ZIP_DEFAULT);
        assert_eq!(writer.current_endian(), Endian::Big);
        assert_eq!(writer.current_compression(), Compression::ZIP_DEFAULT);
        let cloned = writer.clone();
        assert_eq!(cloned.current_endian(), Endian::Big);
        assert_ne!(format!("{cloned:?}"), "");

        let bad_entry = ResourceEntry::new("/demo.mod/Bad.class", vec![1])
            .with_compression(Compression::Zip(99));
        assert!(matches!(
            writer.add_entry(bad_entry),
            Err(Error::InvalidCompressionLevel(99))
        ));

        let bad_writer = ImageWriter::new().compression(Compression::Zip(99));
        assert!(matches!(
            bad_writer.to_bytes(),
            Err(Error::InvalidCompressionLevel(99))
        ));
    }

    #[test]
    fn test_perfect_hash_grows_table_on_parity_collision_and_tree_edge_cases() -> Result<()> {
        // Two paths with identical byte-XOR parity always share the same hash mod 2 for every
        // seed, forcing place_collided_bucket to hit PERFECT_HASH_RETRY_LIMIT and grow table_len
        // from 2 to 3 (creating a sparse table with an empty hash slot).
        for endian in [Endian::Little, Endian::Big] {
            let mut writer = ImageWriter::new()
                .endian(endian)
                .include_tree_resources(false);
            writer.add_resource("/a/b", b"one".to_vec())?;
            writer.add_resource("/a/d", b"two".to_vec())?;
            let bytes = writer.to_bytes()?;
            let image = Image::from_bytes(bytes)?;
            assert!(image.info().table_length() > image.info().resource_count());
            assert_eq!(image.get_resource("/a/b")?.data(), b"one");
            assert_eq!(image.get_resource("/a/d")?.data(), b"two");
            assert!(!image.has_resource("/a/c"));
            assert_eq!(image.iter().len(), 2);
            assert_eq!(image.iter().count(), 2);
        }

        // ResourceTree::build ignores malformed paths gracefully
        let tree = ResourceTree::build(&[
            "no_leading_slash".to_string(),
            "/single".to_string(),
            "/mod.a/p/sub/A.class".to_string(),
            "/mod.b/p/B.class".to_string(),
        ]);
        let mut offset = 0usize;
        let mut strings = StringsWriter::new();
        let mut locations = Vec::new();
        tree.add_locations(&mut offset, &mut strings, &mut locations)?;
        assert!(locations.iter().any(|l| l.full_name == "/packages/p"));
        Ok(())
    }
}
