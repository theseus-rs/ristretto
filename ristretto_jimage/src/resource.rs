//! Resource types for Image files.

use crate::Image;
use crate::Result;
use crate::index::{Index, ResourceLookup};
use byteorder::ByteOrder;
use std::borrow::Cow;

/// A resource entry in the Image file.
#[derive(Clone, Debug)]
pub struct Resource<'a> {
    /// The module name of the resource.
    module: Cow<'a, str>,
    /// The parent directory path.
    parent: Cow<'a, str>,
    /// The base name of the resource.
    base: Cow<'a, str>,
    /// The extension of the resource.
    extension: Cow<'a, str>,
    /// Content offset relative to the start of the data section.
    offset: usize,
    /// Compressed byte size in the data section (`0` if stored uncompressed).
    compressed_size: usize,
    /// Uncompressed byte size of the resource.
    uncompressed_size: usize,
    /// The (decompressed) resource data.
    data: Cow<'a, [u8]>,
}

impl<'a> Resource<'a> {
    /// Constructs a `Resource` from raw bytes at the given table index.
    pub(crate) fn from_bytes<T: ByteOrder>(image: &'a Image, index: usize) -> Result<Self> {
        let attribute_offset = Index::get_attribute_offset::<T>(image, index)?;
        let attributes = Index::get_attributes(image, attribute_offset)?;
        let module = Index::get_optional_string(image, attributes.module_offset())?;
        let parent = Index::get_optional_string(image, attributes.parent_offset())?;
        let base = Index::get_optional_string(image, attributes.base_offset())?;
        let extension = Index::get_optional_string(image, attributes.extension_offset())?;
        Self::from_lookup(
            image,
            ResourceLookup {
                attributes,
                module,
                parent,
                base,
                extension,
            },
        )
    }

    /// Constructs a `Resource` from already-parsed index lookup metadata without re-reading
    /// attribute or string-table entries.
    pub(crate) fn from_lookup(image: &'a Image, lookup: ResourceLookup<'a>) -> Result<Self> {
        let data = Index::get_data(image, &lookup.attributes)?;
        Ok(Self {
            module: lookup.module,
            parent: lookup.parent,
            base: lookup.base,
            extension: lookup.extension,
            offset: lookup.attributes.offset(),
            compressed_size: lookup.attributes.compressed_size(),
            uncompressed_size: lookup.attributes.uncompressed_size(),
            data,
        })
    }

    /// Returns the module of the resource.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Returns the parent of the resource.
    #[must_use]
    pub fn parent(&self) -> &str {
        &self.parent
    }

    /// Returns the base of the resource.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Returns the extension of the resource.
    #[must_use]
    pub fn extension(&self) -> &str {
        &self.extension
    }

    /// Returns the content offset relative to the start of the data section.
    #[must_use]
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Returns the compressed size in bytes (`0` if the resource is stored uncompressed).
    #[must_use]
    pub fn compressed_size(&self) -> usize {
        self.compressed_size
    }

    /// Returns the uncompressed size in bytes.
    #[must_use]
    pub fn uncompressed_size(&self) -> usize {
        self.uncompressed_size
    }

    /// Returns the resource data (transparently decompressed if stored compressed).
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Returns the resource name excluding the module.
    #[must_use]
    pub fn name(&self) -> String {
        let capacity = self.parent.len() + self.base.len() + self.extension.len() + 2;
        let mut name = String::with_capacity(capacity);
        if !self.parent.is_empty() {
            name.push_str(&self.parent);
            name.push('/');
        }
        name.push_str(&self.base);

        if !self.extension.is_empty() {
            name.push('.');
            name.push_str(&self.extension);
        }

        name
    }

    /// Returns the full resource name including the module.
    #[must_use]
    pub fn full_name(&self) -> String {
        if self.module.is_empty() {
            return self.name();
        }

        let name = self.name();
        let capacity = self.module.len() + name.len() + 2;
        let mut full_name = String::with_capacity(capacity);
        full_name.push('/');
        full_name.push_str(&self.module);
        full_name.push('/');
        full_name.push_str(&name);
        full_name
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_utils::{CLASS_DATA, STRING_NAME, write_standard_big_endian_image};
    use byteorder::BigEndian;

    #[test]
    fn test_name() {
        let resource = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("String".to_string()),
            extension: Cow::Owned("class".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource.name(), "java/lang/String.class");

        let resource_no_parent = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned(String::new()),
            base: Cow::Owned("no_parent".to_string()),
            extension: Cow::Owned("txt".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_no_parent.name(), "no_parent.txt");

        let resource_no_extension = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("no_extension".to_string()),
            extension: Cow::Owned(String::new()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_no_extension.name(), "java/lang/no_extension");

        let resource_no_module = Resource {
            module: Cow::Owned(String::new()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("String".to_string()),
            extension: Cow::Owned("class".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_no_module.name(), "java/lang/String.class");

        let resource_only_base = Resource {
            module: Cow::Owned(String::new()),
            parent: Cow::Owned(String::new()),
            base: Cow::Owned("README".to_string()),
            extension: Cow::Owned(String::new()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_only_base.name(), "README");
    }

    #[test]
    fn test_full_name() {
        let resource = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("String".to_string()),
            extension: Cow::Owned("class".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource.full_name(), "/java.base/java/lang/String.class");

        let resource_no_parent = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned(String::new()),
            base: Cow::Owned("no_parent".to_string()),
            extension: Cow::Owned("txt".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_no_parent.full_name(), "/java.base/no_parent.txt");

        let resource_no_extension = Resource {
            module: Cow::Owned("java.base".to_string()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("no_extension".to_string()),
            extension: Cow::Owned(String::new()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(
            resource_no_extension.full_name(),
            "/java.base/java/lang/no_extension"
        );

        let resource_no_module = Resource {
            module: Cow::Owned(String::new()),
            parent: Cow::Owned("java/lang".to_string()),
            base: Cow::Owned("String".to_string()),
            extension: Cow::Owned("class".to_string()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_no_module.full_name(), "java/lang/String.class");

        let resource_only_base = Resource {
            module: Cow::Owned(String::new()),
            parent: Cow::Owned(String::new()),
            base: Cow::Owned("README".to_string()),
            extension: Cow::Owned(String::new()),
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            data: Cow::Owned(Vec::new()),
        };
        assert_eq!(resource_only_base.full_name(), "README");
    }

    #[test]
    fn test_from_bytes() -> Result<()> {
        let temp_file = write_standard_big_endian_image()?;
        let image = Image::from_file(temp_file.path())?;
        let resource = Resource::from_bytes::<BigEndian>(&image, 2)?;
        assert_eq!(resource.module(), "java.base");
        assert_eq!(resource.parent(), "java/lang");
        assert_eq!(resource.base(), "String");
        assert_eq!(resource.extension(), "class");
        assert_eq!(resource.name(), "java/lang/String.class");
        assert_eq!(resource.full_name(), STRING_NAME);
        assert_eq!(resource.offset(), 25);
        assert_eq!(resource.compressed_size(), 0);
        assert_eq!(resource.uncompressed_size(), CLASS_DATA.len());
        assert_eq!(resource.data(), CLASS_DATA);
        Ok(())
    }
}
