//! A module for reading and parsing Image files.
//!
//! ## File layout
//!
//! ```text
//! ╭───────────────────╮
//! │      Header       │
//! ├───────────────────┤
//! │   Redirect Table  │
//! ├───────────────────┤
//! │ Attribute Offsets │
//! ├───────────────────┤
//! │   Attribute Data  │
//! ├───────────────────┤
//! │      Strings      │
//! ├───────────────────┤
//! │       Data        │
//! ╰───────────────────╯
//! ```

use crate::attribute::Attributes;
use crate::byte_source::ByteSource;
#[cfg(feature = "cli")]
use crate::filter::IncludeFilter;
use crate::header::{HEADER_SIZE, Header, IMAGE_MAGIC, IMAGE_MAGIC_INVERTED};
use crate::index::{Index, build_full_name, mutf8_decode};
use crate::operations::{
    EntryInfo, ExtractReport, ImageInfo, extract_entries, is_tree_info_resource,
};
#[cfg(feature = "cli")]
use crate::operations::{VerifyReport, verify_entries};
use crate::{Error, Resource, Result};
use byteorder::{BigEndian, ByteOrder, LittleEndian};
use std::collections::BTreeSet;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::size_of;
use std::path::Path;

/// Fast non-cryptographic hasher for integer string-table offsets during single-pass `JImage` scans.
#[derive(Default)]
struct OffsetHasher(u64);

impl Hasher for OffsetHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.rotate_left(5) ^ u64::from(byte);
            self.0 = self.0.wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type OffsetHashMap<V> = std::collections::HashMap<usize, V, BuildHasherDefault<OffsetHasher>>;
type OffsetHashSet = std::collections::HashSet<usize, BuildHasherDefault<OffsetHasher>>;

/// Result of scanning a `JImage` index for its package-to-module mapping:
/// `(modules, packages)` where each `(package, module_index)` indexes into `modules`.
pub type PackageModuleIndex = (Vec<String>, Vec<(String, u16)>);

/// Byte order of a `JImage` file, detected from its magic number (`0xCAFEDADA`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endian {
    /// Little-endian byte order (`[0xDA, 0xDA, 0xFE, 0xCA]`).
    Little,
    /// Big-endian byte order (`[0xCA, 0xFE, 0xDA, 0xDA]`).
    Big,
}

impl Endian {
    /// Returns the native byte order of the current target platform.
    #[must_use]
    pub fn native() -> Self {
        if cfg!(target_endian = "little") {
            Self::Little
        } else {
            Self::Big
        }
    }
}

/// A representation of an Image file.
#[derive(Debug)]
pub struct Image {
    endian: Endian,
    byte_source: ByteSource,
    header: Header,
}

impl Image {
    /// Creates a new `Image` instance from the given file path.
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be read or if it is not a valid Image file.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use ristretto_jimage::Image;
    /// use std::path::PathBuf;
    ///
    /// fn main() -> ristretto_jimage::Result<()> {
    ///     // Typically found at $JAVA_HOME/lib/modules
    ///     let path = PathBuf::from("/path/to/java/lib/modules");
    ///     let image = Image::from_file(&path)?;
    ///     Ok(())
    /// }
    /// ```
    pub fn from_file(path: &Path) -> Result<Self> {
        let byte_source = ByteSource::from(path)?;
        Self::from_byte_source(byte_source)
    }

    /// Creates a new `Image` instance from an in-memory `JImage` byte buffer.
    ///
    /// # Errors
    ///
    /// Returns an error if `bytes` does not contain a valid `JImage` header.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_byte_source(ByteSource::Bytes(bytes))
    }

    fn from_byte_source(byte_source: ByteSource) -> Result<Self> {
        let (endian, header) = {
            let bytes = byte_source.get_bytes(0..HEADER_SIZE)?;
            let header_bytes = bytes.as_ref();
            let Some(magic) = header_bytes.get(..4) else {
                return Err(Error::InvalidIndex(0));
            };
            let endian = endian_from_magic(magic)?;
            let header = match endian {
                Endian::Little => Header::from_bytes::<LittleEndian>(header_bytes)?,
                Endian::Big => Header::from_bytes::<BigEndian>(header_bytes)?,
            };
            (endian, header)
        };
        let Some(data_offset) = header.checked_data_offset() else {
            return Err(Error::InvalidIndex(0));
        };
        if data_offset > byte_source.len()? {
            return Err(Error::InvalidIndex(data_offset));
        }
        let byte_source = byte_source.cache_prefix(data_offset)?;

        Ok(Self {
            endian,
            byte_source,
            header,
        })
    }

    /// Returns the byte order of this `JImage` file.
    #[must_use]
    pub fn endian(&self) -> Endian {
        self.endian
    }

    /// Returns detailed header metadata for this `JImage` file (matching `jimage info`).
    #[must_use]
    pub fn info(&self) -> ImageInfo {
        ImageInfo::from_header(&self.header)
    }

    /// Returns a reference to the underlying byte source.
    pub(crate) fn byte_source(&self) -> &ByteSource {
        &self.byte_source
    }

    /// Returns a reference to the header of the Image file.
    pub(crate) fn header(&self) -> &Header {
        &self.header
    }

    /// Loads the [`Resource`] at the given table slot index.
    pub(crate) fn resource_at_slot(&'_ self, slot_index: usize) -> Result<Resource<'_>> {
        match self.endian {
            Endian::Little => Resource::from_bytes::<LittleEndian>(self, slot_index),
            Endian::Big => Resource::from_bytes::<BigEndian>(self, slot_index),
        }
    }

    /// Returns `true` if a resource with the exact full `name` exists in this image, without
    /// decompressing resource payloads or constructing the full path.
    #[must_use]
    pub fn has_resource(&self, name: &str) -> bool {
        match self.endian {
            Endian::Little => Index::get_resource_offset::<LittleEndian>(self, name).is_ok(),
            Endian::Big => Index::get_resource_offset::<BigEndian>(self, name).is_ok(),
        }
    }

    /// Retrieves a resource by name, transparently decompressing compressed resources.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource cannot be found or if there is an issue reading or
    /// decompressing it.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use ristretto_jimage::Image;
    /// use std::path::PathBuf;
    ///
    /// fn main() -> ristretto_jimage::Result<()> {
    ///     // Typically found at $JAVA_HOME/lib/modules
    ///     let path = PathBuf::from("/path/to/java/lib/modules");
    ///     let image = Image::from_file(&path)?;
    ///     let resource_name = "/java.base/java/lang/Object.class";
    ///     let resource = image.get_resource(resource_name)?;
    ///     assert_eq!(resource_name, resource.full_name());
    ///     Ok(())
    /// }
    /// ```
    pub fn get_resource(&'_ self, name: &str) -> Result<Resource<'_>> {
        match self.endian {
            Endian::Little => self.get_resource_with_endian::<LittleEndian>(name),
            Endian::Big => self.get_resource_with_endian::<BigEndian>(name),
        }
    }

    fn get_resource_with_endian<T: ByteOrder>(&'_ self, name: &str) -> Result<Resource<'_>> {
        let (slot, lookup) = Index::lookup_resource::<T>(self, name)?;
        let Some(lookup) = lookup else {
            return Err(Error::InvalidIndex(slot));
        };
        Resource::from_lookup(self, lookup)
    }

    /// Looks up `/packages/<dotted_package>` in `O(1)` time and returns `(module_name, is_empty)`
    /// pairs for every module that owns or has descendants under `dotted_package`.
    ///
    /// Returns `Ok(None)` if no `/packages/<dotted_package>` tree entry exists in the image.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource payload or string table entry cannot be read.
    pub fn find_package_modules(
        &self,
        dotted_package: &str,
    ) -> Result<Option<Vec<(String, bool)>>> {
        match self.endian {
            Endian::Little => self.find_package_modules_with_endian::<LittleEndian>(dotted_package),
            Endian::Big => self.find_package_modules_with_endian::<BigEndian>(dotted_package),
        }
    }

    fn find_package_modules_with_endian<T: ByteOrder>(
        &self,
        dotted_package: &str,
    ) -> Result<Option<Vec<(String, bool)>>> {
        let path = format!("/packages/{dotted_package}");
        let (_, Some(lookup)) = Index::lookup_resource::<T>(self, &path)? else {
            return Ok(None);
        };
        let data = Index::get_data(self, &lookup.attributes)?;
        let (chunks, remainder) = data.as_chunks::<8>();
        if !remainder.is_empty() {
            return Err(Error::InvalidAttributeData);
        }
        let strings = self
            .byte_source
            .get_bytes(self.header.strings_offset()..self.header.data_offset())?;
        let mut out = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let is_empty = T::read_u32(&chunk[0..4]) != 0;
            let str_off = usize::try_from(T::read_u32(&chunk[4..8]))?;
            let mod_name = string_from_table(&strings, str_off)?;
            if mod_name.is_empty() {
                return Err(Error::InvalidIndex(str_off));
            }
            out.push((mutf8_decode(mod_name).into_owned(), is_empty));
        }
        Ok(Some(out))
    }

    /// Returns the names of modules with root `module-info.class` resources.
    ///
    /// This reads only resource index metadata and does not load resource data.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn module_names(&self) -> Result<BTreeSet<String>> {
        match self.endian {
            Endian::Little => self.module_names_with_endian::<LittleEndian>(),
            Endian::Big => self.module_names_with_endian::<BigEndian>(),
        }
    }

    /// Scans the `JImage` index in a single pass and returns `(modules, packages)` mapping each
    /// package containing at least one non-`module-info` `.class` resource to its defining module
    /// index in `modules`.
    ///
    /// Unlike [`Self::list_entries`], this deduplicates `parent_offset` integers directly against
    /// the string table without allocating or sorting all class entry names.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn package_modules(&self) -> Result<PackageModuleIndex> {
        let (index, _) = self.package_and_root_modules()?;
        Ok(index)
    }

    /// Scans the `JImage` index in a single pass and returns both the package-to-module index and the
    /// sorted list of module names that have a root `/<module>/module-info.class` entry.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn package_and_root_modules(&self) -> Result<(PackageModuleIndex, Vec<String>)> {
        match self.endian {
            Endian::Little => self.package_and_root_modules_with_endian::<LittleEndian>(),
            Endian::Big => self.package_and_root_modules_with_endian::<BigEndian>(),
        }
    }

    fn package_and_root_modules_with_endian<T: ByteOrder>(
        &self,
    ) -> Result<(PackageModuleIndex, Vec<String>)> {
        let attribute_offsets = self
            .byte_source
            .get_bytes(self.header.attribute_offsets()..self.header.attribute_data_offset())?;
        let attribute_data = self
            .byte_source
            .get_bytes(self.header.attribute_data_offset()..self.header.strings_offset())?;
        let strings = self
            .byte_source
            .get_bytes(self.header.strings_offset()..self.header.data_offset())?;

        let mut modules: Vec<String> = Vec::with_capacity(100);
        let mut module_by_offset: OffsetHashMap<u16> =
            OffsetHashMap::with_capacity_and_hasher(100, BuildHasherDefault::default());
        let mut seen_parents: OffsetHashSet =
            OffsetHashSet::with_capacity_and_hasher(1_200, BuildHasherDefault::default());
        let mut packages: Vec<(String, u16)> = Vec::with_capacity(1_200);
        let mut root_modules: BTreeSet<String> = BTreeSet::new();
        let mut class_ext_offset: Option<usize> = None;
        let mut module_info_base_offset: Option<usize> = None;

        for index in 0..self.header.table_length() {
            let offset_index = index
                .checked_mul(size_of::<u32>())
                .ok_or(Error::InvalidIndex(index))?;
            let offset_end = offset_index
                .checked_add(size_of::<u32>())
                .ok_or(Error::InvalidIndex(offset_index))?;
            let offset_bytes = attribute_offsets
                .get(offset_index..offset_end)
                .ok_or(Error::InvalidIndex(offset_index))?;
            let attribute_offset = usize::try_from(T::read_u32(offset_bytes))?;
            let attributes = Attributes::from_slice(&attribute_data, attribute_offset)?;
            if attributes.is_empty() {
                continue;
            }

            let ext_offset = attributes.extension_offset();
            if let Some(known_class_ext) = class_ext_offset {
                if ext_offset != known_class_ext
                    && string_from_table(&strings, ext_offset)? != b"class"
                {
                    continue;
                }
            } else if string_from_table(&strings, ext_offset)? == b"class" {
                class_ext_offset = Some(ext_offset);
            } else {
                continue;
            }

            let parent_offset = attributes.parent_offset();
            let parent_bytes = if parent_offset != 0 && seen_parents.contains(&parent_offset) {
                continue;
            } else {
                string_from_table(&strings, parent_offset)?
            };

            let module_offset = attributes.module_offset();
            let module_bytes = string_from_table(&strings, module_offset)?;
            if module_bytes.is_empty() || module_bytes == b"modules" || module_bytes == b"packages"
            {
                continue;
            }

            if parent_bytes.is_empty() {
                let base_offset = attributes.base_offset();
                let is_module_info = if let Some(known) = module_info_base_offset {
                    base_offset == known
                        || string_from_table(&strings, base_offset)? == b"module-info"
                } else if string_from_table(&strings, base_offset)? == b"module-info" {
                    module_info_base_offset = Some(base_offset);
                    true
                } else {
                    false
                };
                if is_module_info {
                    root_modules.insert(mutf8_decode(module_bytes).into_owned());
                    continue;
                }
                if seen_parents.contains(&parent_offset) {
                    continue;
                }
            }

            let module_index = if let Some(&idx) = module_by_offset.get(&module_offset) {
                idx
            } else {
                let module_str = mutf8_decode(module_bytes).into_owned();
                let idx = if let Some(pos) = modules.iter().position(|m| m == &module_str) {
                    u16::try_from(pos).map_err(|_| Error::InvalidIndex(pos))?
                } else {
                    let idx = u16::try_from(modules.len())
                        .map_err(|_| Error::InvalidIndex(modules.len()))?;
                    modules.push(module_str);
                    idx
                };
                module_by_offset.insert(module_offset, idx);
                idx
            };

            seen_parents.insert(parent_offset);
            let pkg = mutf8_decode(parent_bytes).into_owned();
            packages.push((pkg, module_index));
        }

        Ok(((modules, packages), root_modules.into_iter().collect()))
    }

    fn module_names_with_endian<T: ByteOrder>(&self) -> Result<BTreeSet<String>> {
        let attribute_offsets = self
            .byte_source
            .get_bytes(self.header.attribute_offsets()..self.header.attribute_data_offset())?;
        let attribute_data = self
            .byte_source
            .get_bytes(self.header.attribute_data_offset()..self.header.strings_offset())?;
        let strings = self
            .byte_source
            .get_bytes(self.header.strings_offset()..self.header.data_offset())?;
        let mut module_names = BTreeSet::new();
        for index in 0..self.header.table_length() {
            let Some(offset_index) = index.checked_mul(size_of::<u32>()) else {
                return Err(Error::InvalidIndex(index));
            };
            let Some(offset_end) = offset_index.checked_add(size_of::<u32>()) else {
                return Err(Error::InvalidIndex(offset_index));
            };
            let Some(offset_bytes) = attribute_offsets.get(offset_index..offset_end) else {
                return Err(Error::InvalidIndex(offset_index));
            };
            let attribute_offset = usize::try_from(T::read_u32(offset_bytes))?;
            let attributes = Attributes::from_slice(&attribute_data, attribute_offset)?;
            if attributes.is_empty() {
                continue;
            }
            if string_from_table(&strings, attributes.parent_offset())? != b""
                || string_from_table(&strings, attributes.base_offset())? != b"module-info"
                || string_from_table(&strings, attributes.extension_offset())? != b"class"
            {
                continue;
            }
            let module_bytes = string_from_table(&strings, attributes.module_offset())?;
            if module_bytes.is_empty() {
                continue;
            }
            module_names.insert(mutf8_decode(module_bytes).into_owned());
        }
        Ok(module_names)
    }

    /// Returns all occupied entry full names in the image, sorted lexicographically (matching
    /// `OpenJDK` `BasicImageReader.getEntryNames()`, including `/modules` and `/packages` entries).
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn entry_names(&self) -> Result<Vec<String>> {
        let entries = self.collect_entries(true, |_| true)?;
        Ok(entries
            .into_iter()
            .map(|entry| entry.full_name().to_string())
            .collect())
    }

    /// Lists all non-tree-info resource entries (excluding `/modules*` and `/packages*`) sorted by
    /// full name, reading index metadata only.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn list_entries(&self) -> Result<Vec<EntryInfo>> {
        self.collect_entries(false, |_| true)
    }

    /// Lists non-tree-info resource entries matching `predicate`, sorted by full name.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    pub fn list_entries_matching(
        &self,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<Vec<EntryInfo>> {
        self.collect_entries(false, predicate)
    }

    /// Lists non-tree-info resource entries matching an optional [`IncludeFilter`], sorted by full
    /// name.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read.
    #[cfg(feature = "cli")]
    pub fn list(&self, filter: Option<&IncludeFilter>) -> Result<Vec<EntryInfo>> {
        match filter {
            Some(filter) => self.collect_entries(false, |path| filter.matches(path)),
            None => self.list_entries(),
        }
    }

    /// Extracts all non-tree-info resources into `target_dir`.
    ///
    /// # Errors
    ///
    /// Returns an error if reading, decompressing, directory creation, path-traversal validation,
    /// or file writing fails.
    pub fn extract_to(&self, target_dir: &Path) -> Result<ExtractReport> {
        let entries = self.list_entries()?;
        extract_entries(self, target_dir, &entries)
    }

    /// Extracts all non-tree-info resources matching `predicate` into `target_dir`.
    ///
    /// # Errors
    ///
    /// Returns an error if reading, decompressing, directory creation, path-traversal validation,
    /// or file writing fails.
    pub fn extract_to_matching(
        &self,
        target_dir: &Path,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<ExtractReport> {
        let entries = self.list_entries_matching(predicate)?;
        extract_entries(self, target_dir, &entries)
    }

    /// Extracts non-tree-info resources matching an optional [`IncludeFilter`] into `target_dir`.
    ///
    /// # Errors
    ///
    /// Returns an error if reading, decompressing, directory creation, path-traversal validation,
    /// or file writing fails.
    #[cfg(feature = "cli")]
    pub fn extract(
        &self,
        target_dir: &Path,
        filter: Option<&IncludeFilter>,
    ) -> Result<ExtractReport> {
        let entries = self.list(filter)?;
        extract_entries(self, target_dir, &entries)
    }

    /// Verifies every `.class` entry (excluding `module-info.class`) matching an optional
    /// [`IncludeFilter`] using `ristretto_classfile`.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource index cannot be read. Individual `.class` verification
    /// errors are collected inside the returned [`VerifyReport`].
    #[cfg(feature = "cli")]
    pub fn verify(&self, filter: Option<&IncludeFilter>) -> Result<VerifyReport> {
        let entries = self.list(filter)?;
        Ok(verify_entries(self, &entries))
    }

    fn collect_entries(
        &self,
        include_tree_info: bool,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<Vec<EntryInfo>> {
        match self.endian {
            Endian::Little => {
                self.collect_entries_with_endian::<LittleEndian>(include_tree_info, predicate)
            }
            Endian::Big => {
                self.collect_entries_with_endian::<BigEndian>(include_tree_info, predicate)
            }
        }
    }

    fn collect_entries_with_endian<T: ByteOrder>(
        &self,
        include_tree_info: bool,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<Vec<EntryInfo>> {
        let attribute_offsets = self
            .byte_source
            .get_bytes(self.header.attribute_offsets()..self.header.attribute_data_offset())?;
        let attribute_data = self
            .byte_source
            .get_bytes(self.header.attribute_data_offset()..self.header.strings_offset())?;
        let strings = self
            .byte_source
            .get_bytes(self.header.strings_offset()..self.header.data_offset())?;

        let capacity = self
            .header
            .resources_count()
            .min(self.header.table_length());
        let mut entries = Vec::with_capacity(capacity);
        for slot_index in 0..self.header.table_length() {
            let Some(offset_index) = slot_index.checked_mul(size_of::<u32>()) else {
                return Err(Error::InvalidIndex(slot_index));
            };
            let Some(offset_end) = offset_index.checked_add(size_of::<u32>()) else {
                return Err(Error::InvalidIndex(offset_index));
            };
            let Some(offset_bytes) = attribute_offsets.get(offset_index..offset_end) else {
                return Err(Error::InvalidIndex(offset_index));
            };
            let attribute_offset = usize::try_from(T::read_u32(offset_bytes))?;
            let attributes = Attributes::from_slice(&attribute_data, attribute_offset)?;
            if attributes.is_empty() {
                continue;
            }

            let module = optional_string_from_table(&strings, attributes.module_offset())?;
            let parent = optional_string_from_table(&strings, attributes.parent_offset())?;
            let base = optional_string_from_table(&strings, attributes.base_offset())?;
            let extension = optional_string_from_table(&strings, attributes.extension_offset())?;
            let full_name = build_full_name(&module, &parent, &base, &extension);

            if !include_tree_info && is_tree_info_resource(&full_name) {
                continue;
            }
            if !predicate(&full_name) {
                continue;
            }

            entries.push(EntryInfo::new(
                full_name,
                attributes.offset(),
                attributes.uncompressed_size(),
                attributes.compressed_size(),
                slot_index,
            ));
        }

        entries.sort_by(|a, b| a.full_name().cmp(b.full_name()));
        Ok(entries)
    }

    fn slot_is_empty(&self, slot_index: usize) -> bool {
        let attr_offset = match self.endian {
            Endian::Little => Index::get_attribute_offset::<LittleEndian>(self, slot_index),
            Endian::Big => Index::get_attribute_offset::<BigEndian>(self, slot_index),
        };
        let Ok(attr_offset) = attr_offset else {
            return false;
        };
        if attr_offset != 0 {
            return false;
        }
        // Offset 0 is empty iff byte 0 of attribute data is ATTRIBUTE_END (0x00).
        let pos = self.header.attribute_data_offset();
        let Some(end) = pos.checked_add(1) else {
            return false;
        };
        self.byte_source
            .get_bytes(pos..end)
            .is_ok_and(|bytes| bytes.first() == Some(&0))
    }

    /// Returns an iterator over all occupied resources in the Image file.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use ristretto_jimage::Image;
    /// use std::path::PathBuf;
    ///
    /// fn main() -> ristretto_jimage::Result<()> {
    ///     // Typically found at $JAVA_HOME/lib/modules
    ///     let path = PathBuf::from("/path/to/java/lib/modules");
    ///     let image = Image::from_file(&path)?;
    ///     for (index, resource) in image.iter().enumerate() {
    ///         let resource = resource?;
    ///         println!("Resource [{index}]: {}", resource.full_name());
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn iter(&self) -> ImageIterator<'_> {
        let table_length = self.header.table_length();
        let remaining = if table_length == self.header.resources_count() {
            table_length
        } else {
            (0..table_length)
                .filter(|&slot| !self.slot_is_empty(slot))
                .count()
        };
        ImageIterator {
            image: self,
            current_index: 0,
            total_slots: table_length,
            remaining,
        }
    }
}

fn string_from_table(strings: &[u8], offset: usize) -> Result<&[u8]> {
    let Some(bytes) = strings.get(offset..) else {
        return Err(Error::InvalidIndex(offset));
    };
    let Some(length) = memchr::memchr(0, bytes) else {
        return Err(Error::InvalidIndex(offset));
    };
    let Some(slice) = bytes.get(..length) else {
        return Err(Error::InvalidIndex(offset));
    };
    Ok(slice)
}

fn optional_string_from_table(strings: &[u8], offset: usize) -> Result<std::borrow::Cow<'_, str>> {
    if offset == 0 {
        return Ok(std::borrow::Cow::Borrowed(""));
    }
    let bytes = string_from_table(strings, offset)?;
    Ok(mutf8_decode(bytes))
}

/// Determines the endian from the magic bytes.
///
/// # Errors
/// Returns an error if the magic bytes do not match any known endian.
fn endian_from_magic(bytes: &[u8]) -> Result<Endian> {
    if bytes == IMAGE_MAGIC_INVERTED {
        return Ok(Endian::Little);
    } else if bytes == IMAGE_MAGIC {
        return Ok(Endian::Big);
    }
    Err(Error::InvalidMagicBytes(bytes.to_vec()))
}

/// Iterator for Image resources.
#[derive(Debug)]
pub struct ImageIterator<'a> {
    image: &'a Image,
    current_index: usize,
    total_slots: usize,
    remaining: usize,
}

impl<'a> Iterator for ImageIterator<'a> {
    type Item = Result<Resource<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.current_index < self.total_slots {
            let slot = self.current_index;
            self.current_index += 1;
            if self.image.slot_is_empty(slot) {
                continue;
            }
            self.remaining = self.remaining.saturating_sub(1);
            let resource_result = match self.image.endian {
                Endian::Little => Resource::from_bytes::<LittleEndian>(self.image, slot),
                Endian::Big => Resource::from_bytes::<BigEndian>(self.image, slot),
            };
            return Some(resource_result);
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<'a> IntoIterator for &'a Image {
    type Item = Result<Resource<'a>>;
    type IntoIter = ImageIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl ExactSizeIterator for ImageIterator<'_> {
    fn len(&self) -> usize {
        self.remaining
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byte_source::ByteSource;
    use crate::header::Header;
    use crate::index::Index;
    use crate::test_utils::{
        CLASS_DATA, EXT_DATA, EXT_NAME, MODULE_INFO_DATA, MODULE_INFO_NAME, STRING_NAME,
        write_extensionless_big_endian_image, write_standard_big_endian_image,
        write_standard_little_endian_image,
    };
    use byteorder::BigEndian;
    use std::borrow::Cow;
    use std::fs::File;
    use std::io::Write;
    use std::sync::Mutex;
    use tempfile::NamedTempFile;

    #[test]
    fn test_endian_from_magic() -> Result<()> {
        assert_eq!(
            endian_from_magic(&[0xDA, 0xDA, 0xFE, 0xCA])?,
            Endian::Little
        );
        assert_eq!(endian_from_magic(&[0xCA, 0xFE, 0xDA, 0xDA])?, Endian::Big);
        assert!(endian_from_magic(&[0x00, 0x00, 0x00, 0x00]).is_err());

        Ok(())
    }

    #[test]
    fn test_from_file_rejects_invalid_magic() -> Result<()> {
        let temp_file = write_bytes(&[0; 28])?;
        assert!(matches!(
            Image::from_file(temp_file.path()),
            Err(Error::InvalidMagicBytes(bytes)) if bytes == vec![0, 0, 0, 0]
        ));
        Ok(())
    }

    #[test]
    fn test_big_endian_get_resource_and_iter() -> Result<()> {
        let temp_file = write_standard_big_endian_image()?;
        let image = Image::from_file(temp_file.path())?;
        assert_eq!(image.endian(), Endian::Big);

        let module_info = image.get_resource(MODULE_INFO_NAME)?;
        assert_eq!(module_info.module(), "java.base");
        assert_eq!(module_info.parent(), "");
        assert_eq!(module_info.base(), "module-info");
        assert_eq!(module_info.extension(), "class");
        assert_eq!(module_info.name(), "module-info.class");
        assert_eq!(module_info.full_name(), MODULE_INFO_NAME);
        assert_eq!(module_info.data(), MODULE_INFO_DATA);

        let ext = image.get_resource(EXT_NAME)?;
        assert_eq!(ext.module(), "mod");
        assert_eq!(ext.name(), "base.ext");
        assert_eq!(ext.data(), EXT_DATA);

        let class = image.get_resource(STRING_NAME)?;
        assert_eq!(class.parent(), "java/lang");
        assert_eq!(class.full_name(), STRING_NAME);
        assert_eq!(class.data(), CLASS_DATA);

        assert!(matches!(
            image.get_resource("/java.base/nope.class"),
            Err(Error::InvalidIndex(2))
        ));

        let mut iterator = image.iter();
        assert_eq!(iterator.len(), 3);
        assert_eq!(iterator.size_hint(), (3, Some(3)));
        assert_eq!(next_full_name(&mut iterator)?, MODULE_INFO_NAME);
        assert_eq!(iterator.len(), 2);
        assert_eq!(next_full_name(&mut iterator)?, EXT_NAME);
        assert_eq!(next_full_name(&mut iterator)?, STRING_NAME);
        assert!(iterator.next().is_none());
        assert_eq!(iterator.size_hint(), (0, Some(0)));

        assert_eq!(
            image.module_names()?,
            BTreeSet::from(["java.base".to_string()])
        );

        let names = (&image)
            .into_iter()
            .map(|resource| resource.map(|resource| resource.full_name()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(names, vec![MODULE_INFO_NAME, EXT_NAME, STRING_NAME]);
        Ok(())
    }

    #[test]
    fn filtered_extraction_matches_the_sorted_index_in_both_byte_orders() -> Result<()> {
        for input in [
            write_standard_big_endian_image()?,
            write_standard_little_endian_image()?,
        ] {
            let image = Image::from_file(input.path())?;
            assert_eq!(
                image.entry_names()?,
                [STRING_NAME, MODULE_INFO_NAME, EXT_NAME]
            );
            let classes = image.list_entries_matching(|name| name.starts_with("/java.base/"))?;
            assert_eq!(
                classes.iter().map(EntryInfo::full_name).collect::<Vec<_>>(),
                [STRING_NAME, MODULE_INFO_NAME]
            );
            let output = tempfile::tempdir()?;
            let report = image.extract_to_matching(output.path(), |name| name == STRING_NAME)?;
            assert_eq!(report.extracted_count(), 1);
            assert_eq!(report.extracted_bytes(), u64::try_from(CLASS_DATA.len())?);
            assert_eq!(
                std::fs::read(output.path().join("java.base/java/lang/String.class"))?,
                CLASS_DATA
            );
            assert!(!output.path().join("java.base/module-info.class").exists());
            assert!(!output.path().join("mod").exists());
            let empty = image.extract_to_matching(output.path(), |name| {
                name == "/java.base/java/lang/Missing.class"
            })?;
            assert_eq!(empty, ExtractReport::default());
        }
        Ok(())
    }

    #[test]
    fn test_little_endian_get_resource_and_iter() -> Result<()> {
        let temp_file = write_standard_little_endian_image()?;
        let image = Image::from_file(temp_file.path())?;
        assert_eq!(image.endian(), Endian::Little);

        let class = image.get_resource(STRING_NAME)?;
        assert_eq!(class.full_name(), STRING_NAME);
        assert_eq!(class.data(), CLASS_DATA);

        let mut iterator = image.iter();
        assert_eq!(next_full_name(&mut iterator)?, MODULE_INFO_NAME);
        assert_eq!(next_full_name(&mut iterator)?, EXT_NAME);
        assert_eq!(next_full_name(&mut iterator)?, STRING_NAME);
        assert!(iterator.next().is_none());
        assert_eq!(
            image.module_names()?,
            BTreeSet::from(["java.base".to_string()])
        );
        Ok(())
    }

    #[test]
    fn test_get_resource_extensionless() -> Result<()> {
        let temp_file = write_extensionless_big_endian_image()?;
        let image = Image::from_file(temp_file.path())?;

        let resource = image.get_resource("/java.base/README")?;
        assert_eq!(resource.full_name(), "/java.base/README");
        assert!(matches!(
            image.get_resource("/java.base/README."),
            Err(Error::InvalidIndex(_))
        ));
        Ok(())
    }

    #[test]
    fn test_index_get_string_decodes_lossy_borrowed_bytes() -> Result<()> {
        let bytes = string_image_bytes(&[0xFF, 0]);
        let image = image_from_byte_source(ByteSource::Bytes(bytes))?;
        let value = Index::get_string(&image, 0)?;
        assert_eq!(value.as_ref(), String::from_utf8_lossy(&[0xFF]).as_ref());
        Ok(())
    }

    #[test]
    fn test_index_get_string_decodes_owned_file_bytes() -> Result<()> {
        let temp_file = write_bytes(&string_image_bytes(b"owned\0"))?;
        let file = File::open(temp_file.path())?;
        let image = image_from_byte_source(ByteSource::File(Mutex::new(file)))?;
        let value = Index::get_string(&image, 0)?;
        assert!(matches!(value, Cow::Owned(value) if value == "owned"));
        Ok(())
    }

    #[test]
    fn test_index_get_string_decodes_lossy_owned_file_bytes() -> Result<()> {
        let temp_file = write_bytes(&string_image_bytes(&[0xFF, 0]))?;
        let file = File::open(temp_file.path())?;
        let image = image_from_byte_source(ByteSource::File(Mutex::new(file)))?;
        let value = Index::get_string(&image, 0)?;
        assert_eq!(value.as_ref(), String::from_utf8_lossy(&[0xFF]).as_ref());
        Ok(())
    }

    fn image_from_byte_source(byte_source: ByteSource) -> Result<Image> {
        let header = Header::from_bytes::<BigEndian>(&byte_source.get_bytes(0..HEADER_SIZE)?)?;
        Ok(Image {
            endian: Endian::Big,
            byte_source,
            header,
        })
    }

    #[test]
    fn test_malformed_header_counts_do_not_oom_or_hang() -> Result<()> {
        // Huge resource_count with empty tables must not pre-allocate gigabytes in list_entries.
        let mut huge_count = Vec::new();
        huge_count.extend_from_slice(&[0xCA, 0xFE, 0xDA, 0xDA]);
        huge_count.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        huge_count.extend_from_slice(&0u32.to_be_bytes());
        huge_count.extend_from_slice(&u32::MAX.to_be_bytes()); // resource_count
        huge_count.extend_from_slice(&0u32.to_be_bytes()); // table_length
        huge_count.extend_from_slice(&0u32.to_be_bytes()); // locations_size
        huge_count.extend_from_slice(&0u32.to_be_bytes()); // strings_size
        let image = Image::from_bytes(huge_count)?;
        assert_eq!(image.list_entries()?, Vec::new());
        assert_eq!(image.iter().count(), 0);

        // Truncated index whose table_length exceeds the backing buffer must be rejected at load.
        let mut huge_table = Vec::new();
        huge_table.extend_from_slice(&[0xCA, 0xFE, 0xDA, 0xDA]);
        huge_table.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        huge_table.extend_from_slice(&0u32.to_be_bytes());
        huge_table.extend_from_slice(&0u32.to_be_bytes()); // resource_count
        huge_table.extend_from_slice(&0x1000_0000u32.to_be_bytes()); // table_length
        huge_table.extend_from_slice(&0u32.to_be_bytes());
        huge_table.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            Image::from_bytes(huge_table),
            Err(Error::InvalidIndex(_))
        ));
        Ok(())
    }

    #[test]
    fn package_lookup_preserves_supplementary_names() -> Result<()> {
        let module = "m\u{10400}";
        let package = "p\u{10401}";
        let path = format!("/{module}/{package}/C\u{10402}.class");
        for endian in [Endian::Little, Endian::Big] {
            let mut writer = crate::ImageWriter::new().endian(endian);
            writer.add_resource(&path, b"class".to_vec())?;
            writer.add_resource(format!("/{module}/module-info.class"), b"info".to_vec())?;
            let image = Image::from_bytes(writer.to_bytes()?)?;
            assert!(image.has_resource(&path));
            assert_eq!(image.get_resource(&path)?.full_name(), path);
            assert_eq!(
                image.find_package_modules(package)?,
                Some(vec![(module.to_string(), false)])
            );
            assert!(image.entry_names()?.contains(&path));
            assert!(image.module_names()?.contains(module));
            assert_eq!(
                image.package_modules()?,
                (vec![module.to_string()], vec![(package.to_string(), 0)])
            );
        }
        Ok(())
    }

    #[test]
    fn package_lookup_decodes_supplementary_module_in_ascii_package() -> Result<()> {
        let mut writer = crate::ImageWriter::new();
        writer.add_resource("/m\u{10400}/pkg/C.class", vec![42])?;
        let image = Image::from_bytes(writer.to_bytes()?)?;
        assert_eq!(
            image.find_package_modules("pkg")?,
            Some(vec![("m\u{10400}".to_string(), false)])
        );
        Ok(())
    }

    #[test]
    fn package_lookup_rejects_partial_record() -> Result<()> {
        let mut writer = crate::ImageWriter::new().include_tree_resources(false);
        writer.add_resource("/packages/p", vec![1])?;
        let image = Image::from_bytes(writer.to_bytes()?)?;
        assert!(image.find_package_modules("p").is_err());
        Ok(())
    }

    #[test]
    fn package_lookup_rejects_empty_module_name() -> Result<()> {
        let mut writer = crate::ImageWriter::new().include_tree_resources(false);
        writer.add_resource("/packages/p", vec![0; 8])?;
        let image = Image::from_bytes(writer.to_bytes()?)?;
        assert!(matches!(
            image.find_package_modules("p"),
            Err(Error::InvalidIndex(0))
        ));
        Ok(())
    }

    #[test]
    fn package_lookup_rejects_truncated_resource() -> Result<()> {
        let mut writer = crate::ImageWriter::new().include_tree_resources(false);
        writer.add_resource("/packages/p", vec![0; 8])?;
        let mut bytes = writer.to_bytes()?;
        bytes.pop();
        let image = Image::from_bytes(bytes)?;
        assert!(image.has_resource("/packages/p"));
        assert!(image.get_resource("/packages/p").is_err());
        assert!(image.find_package_modules("p").is_err());
        Ok(())
    }

    #[test]
    fn package_lookup_rejects_location_name_outside_string_table() -> Result<()> {
        let mut writer = crate::ImageWriter::new().endian(Endian::Big);
        writer.add_resource("/m/p/C.class", b"p\0".to_vec())?;
        let mut bytes = writer.to_bytes()?;
        let image = Image::from_bytes(bytes.clone())?;
        let path = "/packages/p";
        let slot = Index::get_resource_offset::<BigEndian>(&image, path)?;
        let header = image.header();
        let location = header.attribute_data_offset()
            + Index::get_attribute_offset::<BigEndian>(&image, slot)?;
        // This small location encodes one-byte module and base offsets.
        assert_eq!(bytes[location], 1 << 3);
        assert_eq!(bytes[location + 2], 3 << 3);
        for overlap in [0, 1] {
            // The payload supplies either the entire name or just its terminator.
            bytes[location + 3] = u8::try_from(header.strings_size() - overlap)?;
            let start = header.data_offset() - overlap;
            bytes[start..start + 2].copy_from_slice(b"p\0");
            let malformed = Image::from_bytes(bytes.clone())?;
            assert!(matches!(
                malformed.find_package_modules("p"),
                Err(Error::InvalidIndex(_))
            ));
            assert!(!malformed.has_resource(path));
            assert!(malformed.get_resource(path).is_err());
        }
        Ok(())
    }

    #[test]
    fn package_lookup_rejects_module_offset_in_resource_data() -> Result<()> {
        let mut writer = crate::ImageWriter::new()
            .endian(Endian::Big)
            .include_tree_resources(false);
        writer.add_resource("/m/res", b"fake\0".to_vec())?;
        writer.add_resource("/packages/p", vec![0; 8])?;
        let mut bytes = writer.to_bytes()?;
        // The first byte beyond the string table is the 'f' of the unrelated resource.
        let size = Header::from_bytes::<BigEndian>(&bytes[..28])?.strings_size();
        let start = bytes.len() - 4;
        bytes[start..].copy_from_slice(&u32::try_from(size)?.to_be_bytes());
        let image = Image::from_bytes(bytes)?;
        assert!(image.find_package_modules("p").is_err());
        Ok(())
    }

    #[test]
    fn test_find_package_modules() -> Result<()> {
        let mut writer = crate::ImageWriter::new();
        writer.add_resource("/java.base/java/lang/Object.class", b"obj".to_vec())?;
        writer.add_resource("/java.sql/java/sql/Driver.class", b"drv".to_vec())?;
        let image = Image::from_bytes(writer.to_bytes()?)?;

        let java_mods = image.find_package_modules("java")?.expect("java prefix");
        assert!(java_mods.contains(&("java.base".to_string(), true)));
        assert!(java_mods.contains(&("java.sql".to_string(), true)));

        assert_eq!(
            image.find_package_modules("java.lang")?,
            Some(vec![("java.base".to_string(), false)])
        );
        assert_eq!(
            image.find_package_modules("java.sql")?,
            Some(vec![("java.sql".to_string(), false)])
        );
        assert_eq!(image.find_package_modules("does.not.exist")?, None);
        Ok(())
    }

    #[test]
    fn test_get_resource_matches_slot_decode_across_endians_and_byte_sources() -> Result<()> {
        let cases = [
            (
                "/java.base/java/lang/Object.class",
                b"object-bytes".to_vec(),
                "java.base",
                "java/lang",
                "Object",
                "class",
            ),
            (
                "/java.base/module-info.class",
                b"module-info".to_vec(),
                "java.base",
                "",
                "module-info",
                "class",
            ),
            (
                "/java.base/README",
                b"readme-text".to_vec(),
                "java.base",
                "",
                "README",
                "",
            ),
            (
                "/m\u{10400}/p\u{10401}/C\u{10402}.class",
                b"supplementary".to_vec(),
                "m\u{10400}",
                "p\u{10401}",
                "C\u{10402}",
                "class",
            ),
        ];

        for endian in [Endian::Little, Endian::Big] {
            let mut writer = crate::ImageWriter::new().endian(endian);
            for (path, data, ..) in &cases {
                writer.add_resource(*path, data.clone())?;
            }
            let bytes = writer.to_bytes()?;
            let temp_file = write_bytes(&bytes)?;

            let images = [
                Image::from_bytes(bytes)?,
                Image::from_file(temp_file.path())?,
                Image::from_byte_source(ByteSource::File(Mutex::new(File::open(
                    temp_file.path(),
                )?)))?,
            ];

            for image in &images {
                assert_eq!(image.endian(), endian);
                for (path, data, module, parent, base, extension) in &cases {
                    assert!(image.has_resource(path));
                    let resource = image.get_resource(path)?;
                    assert_eq!(resource.module(), *module);
                    assert_eq!(resource.parent(), *parent);
                    assert_eq!(resource.base(), *base);
                    assert_eq!(resource.extension(), *extension);
                    assert_eq!(resource.full_name(), *path);
                    assert_eq!(resource.data(), data.as_slice());

                    let slot = match endian {
                        Endian::Little => Index::get_resource_offset::<LittleEndian>(image, path)?,
                        Endian::Big => Index::get_resource_offset::<BigEndian>(image, path)?,
                    };
                    let by_slot = image.resource_at_slot(slot)?;
                    assert_eq!(resource.module(), by_slot.module());
                    assert_eq!(resource.parent(), by_slot.parent());
                    assert_eq!(resource.base(), by_slot.base());
                    assert_eq!(resource.extension(), by_slot.extension());
                    assert_eq!(resource.offset(), by_slot.offset());
                    assert_eq!(resource.compressed_size(), by_slot.compressed_size());
                    assert_eq!(resource.uncompressed_size(), by_slot.uncompressed_size());
                    assert_eq!(resource.data(), by_slot.data());
                }
                assert!(!image.has_resource("/java.base/missing.class"));
                assert!(matches!(
                    image.get_resource("/java.base/missing.class"),
                    Err(Error::InvalidIndex(_))
                ));
            }
        }
        Ok(())
    }

    fn next_full_name(iterator: &mut ImageIterator<'_>) -> Result<String> {
        let resource = iterator
            .next()
            .transpose()?
            .ok_or(Error::InvalidIndex(usize::MAX))?;
        Ok(resource.full_name())
    }

    fn string_image_bytes(string_bytes: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0xCA, 0xFE, 0xDA, 0xDA]);
        bytes.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        let strings_size =
            u32::try_from(string_bytes.len()).expect("test string table length fits in u32");
        bytes.extend_from_slice(&strings_size.to_be_bytes());
        bytes.extend_from_slice(string_bytes);
        bytes
    }

    fn write_bytes(bytes: &[u8]) -> std::io::Result<NamedTempFile> {
        ristretto_test_util::init_wasi_tempdir();
        let mut temp_file = NamedTempFile::new()?;
        temp_file.write_all(bytes)?;
        temp_file.flush()?;
        Ok(temp_file)
    }

    #[test]
    fn test_offset_hasher_string_table_errors_and_sparse_slots() -> Result<()> {
        let mut hasher = OffsetHasher::default();
        hasher.write(b"abcd");
        assert_ne!(hasher.finish(), 0);

        assert!(matches!(
            string_from_table(b"abc\0", 10),
            Err(Error::InvalidIndex(10))
        ));
        assert!(matches!(
            string_from_table(b"abc", 0),
            Err(Error::InvalidIndex(0))
        ));

        // Parity-colliding 2-entry image creates an empty slot in table_length=3
        for endian in [Endian::Little, Endian::Big] {
            let mut writer = crate::ImageWriter::new()
                .endian(endian)
                .include_tree_resources(false);
            writer.add_resource("/a/b", b"one".to_vec())?;
            writer.add_resource("/a/d", b"two".to_vec())?;
            let image = Image::from_bytes(writer.to_bytes()?)?;
            assert_ne!(format!("{image:?}"), "");
            assert!(!image.slot_is_empty(999));

            let ((mods, pkgs), roots) = image.package_and_root_modules()?;
            assert_eq!(mods, Vec::<String>::new());
            assert_eq!(pkgs, Vec::<(String, u16)>::new());
            assert_eq!(roots, Vec::<String>::new());
            assert!(image.module_names()?.is_empty());
            assert_eq!(image.list_entries()?.len(), 2);

            let iter = image.iter();
            assert_ne!(format!("{iter:?}"), "");
            assert_eq!(iter.len(), 2);
            assert_eq!(iter.count(), 2);
        }
        Ok(())
    }

    #[test]
    fn test_package_and_root_modules_edge_cases() -> Result<()> {
        // Exercises /modules/*.class skip, /packages/*.class skip, multiple module-info.class,
        // and multiple root-level (empty parent) .class files in both byte orders.
        for endian in [Endian::Little, Endian::Big] {
            let mut writer = crate::ImageWriter::new()
                .endian(endian)
                .include_tree_resources(false);
            writer.add_resource("/modules/Skip.class", vec![1])?;
            writer.add_resource("/packages/Skip.class", vec![2])?;
            writer.add_resource("/mod.a/module-info.class", vec![3])?;
            writer.add_resource("/mod.b/module-info.class", vec![4])?;
            writer.add_resource("/mod.a/RootA.class", vec![5])?;
            writer.add_resource("/mod.a/RootB.class", vec![6])?;
            writer.add_resource("/mod.a/pkg/One.class", vec![7])?;
            writer.add_resource("/mod.a/pkg/Two.class", vec![8])?;
            let image = Image::from_bytes(writer.to_bytes()?)?;

            let ((mods, pkgs), roots) = image.package_and_root_modules()?;
            assert_eq!(roots, vec!["mod.a".to_string(), "mod.b".to_string()]);
            assert_eq!(mods, vec!["mod.a".to_string()]);
            assert!(pkgs.iter().any(|(p, _)| p.is_empty()));
            assert!(pkgs.iter().any(|(p, _)| p == "pkg"));
        }

        // Crafted image with duplicate "dup.mod" and duplicate "module-info" at distinct string
        // offsets + a module-info with empty module_offset=0, exercising fallback string comparisons.
        // String table offsets:
        // 0: ""
        // 1: "class"
        // 7: "dup.mod"
        // 15: "dup.mod" (duplicate at different offset)
        // 23: "module-info"
        // 35: "module-info" (duplicate at different offset)
        // 47: "p1"
        // 50: "p2"
        // 53: "A"
        let strings = b"\0class\0dup.mod\0dup.mod\0module-info\0module-info\0p1\0p2\0A\0";
        let mut attr_data = vec![0u8];
        let mut offsets = Vec::new();
        for (m, p, b, e) in [
            (7, 0, 23, 1),   // /dup.mod/module-info.class
            (15, 0, 35, 1),  // /dup.mod/module-info.class via duplicate offsets
            (0, 0, 23, 1),   // empty module_offset module-info.class
            (7, 47, 53, 1),  // /dup.mod/p1/A.class
            (15, 50, 53, 1), // /dup.mod/p2/A.class (duplicate module string offset)
        ] {
            offsets.push(u32::try_from(attr_data.len())?);
            attr_data.extend_from_slice(&Attributes::new(m, p, b, e, 0, 0, 0).to_bytes());
        }
        let table_len = offsets.len();
        let header = Header::new(table_len, table_len, attr_data.len(), strings.len());
        let mut raw = header.to_bytes::<LittleEndian>()?.to_vec();
        for _ in 0..table_len {
            raw.extend_from_slice(&0i32.to_le_bytes());
        }
        for off in &offsets {
            raw.extend_from_slice(&off.to_le_bytes());
        }
        raw.extend_from_slice(&attr_data);
        raw.extend_from_slice(strings);

        let image = Image::from_bytes(raw)?;
        let ((mods, pkgs), roots) = image.package_and_root_modules()?;
        assert_eq!(mods, vec!["dup.mod".to_string()]);
        assert_eq!(roots, vec!["dup.mod".to_string()]);
        assert_eq!(pkgs.len(), 2);
        assert_eq!(
            image.module_names()?,
            BTreeSet::from(["dup.mod".to_string()])
        );
        Ok(())
    }
}
