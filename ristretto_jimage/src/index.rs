//! Image file index
//!
//! ## File layout
//!
//! ```text
//! ╭───────────────────╮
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

use crate::Error::InvalidIndex;
use crate::attribute::Attributes;
use crate::compression;
use crate::header::KEY_SIZE;
use crate::{Image, Result};
use byteorder::ByteOrder;
use std::borrow::Cow;

/// Hash multiplier constant used in the `OpenJDK` `JImage` FNV-1a hash function.
///
/// # References
///
/// - [A Practical Minimal Perfect Hashing Method](http://homepages.dcc.ufmg.br/~nivio/papers/wea05.pdf)
pub(crate) const HASH_MULTIPLIER: u32 = 0x0100_0193;

/// Encodes a Rust UTF-8 string into Java Modified UTF-8 (MUTF-8) bytes matching
/// `jdk.internal.jimage.ImageStringsReader.mutf8FromString`.
pub(crate) fn mutf8_encode(value: &str) -> Vec<u8> {
    if value.is_ascii() && !value.as_bytes().contains(&0) {
        return value.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(value.len());
    for unit in value.encode_utf16() {
        if unit == 0 {
            out.push(0xC0);
            out.push(0x80);
        } else if unit <= 0x007F {
            #[expect(clippy::cast_possible_truncation)]
            out.push(unit as u8);
        } else if unit <= 0x07FF {
            #[expect(clippy::cast_possible_truncation)]
            {
                out.push(0xC0 | ((unit >> 6) as u8 & 0x1F));
                out.push(0x80 | (unit as u8 & 0x3F));
            }
        } else {
            #[expect(clippy::cast_possible_truncation)]
            {
                out.push(0xE0 | ((unit >> 12) as u8 & 0x0F));
                out.push(0x80 | ((unit >> 6) as u8 & 0x3F));
                out.push(0x80 | (unit as u8 & 0x3F));
            }
        }
    }
    out
}

/// Computes the `OpenJDK` `JImage` string hash using the given 32-bit `seed`, matching
/// `jdk.internal.jimage.ImageStringsReader.hashCode(String, int)`.
#[must_use]
pub(crate) fn hash_str(value: &str, seed: u32) -> u32 {
    let mut hash = seed;
    if value.is_ascii() && !value.as_bytes().contains(&0) {
        for &byte in value.as_bytes() {
            hash = hash.wrapping_mul(HASH_MULTIPLIER) ^ u32::from(byte);
        }
    } else {
        for byte in mutf8_encode(value) {
            hash = hash.wrapping_mul(HASH_MULTIPLIER) ^ u32::from(byte);
        }
    }
    hash & 0x7FFF_FFFF
}

/// Reconstructs the canonical full resource name from its attribute string parts.
pub(crate) fn build_full_name(module: &str, parent: &str, base: &str, extension: &str) -> String {
    let capacity = module.len() + parent.len() + base.len() + extension.len() + 4;
    let mut full_name = String::with_capacity(capacity);
    if !module.is_empty() {
        full_name.push('/');
        full_name.push_str(module);
        full_name.push('/');
    }
    if !parent.is_empty() {
        full_name.push_str(parent);
        full_name.push('/');
    }
    full_name.push_str(base);
    if !extension.is_empty() {
        full_name.push('.');
        full_name.push_str(extension);
    }
    full_name
}

/// Provides methods to access the index section of a Image file.
pub(crate) struct Index;

impl Index {
    /// Retrieves the redirect table entry for the given index. Returns the offset into the
    /// attribute offsets table.
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds.
    fn get_redirect_offset<T: ByteOrder>(image: &Image, index: usize) -> Result<i32> {
        let header = image.header();
        if index >= header.table_length() {
            return Err(InvalidIndex(index));
        }
        let redirect_offset = header.redirect_offset();
        let Some(byte_offset) = index.checked_mul(KEY_SIZE) else {
            return Err(InvalidIndex(index));
        };
        let Some(offset_index) = redirect_offset.checked_add(byte_offset) else {
            return Err(InvalidIndex(index));
        };
        let Some(end) = offset_index.checked_add(KEY_SIZE) else {
            return Err(InvalidIndex(offset_index));
        };
        let byte_source = image.byte_source();
        let offset_bytes = byte_source.get_bytes(offset_index..end)?;
        Ok(T::read_i32(&offset_bytes))
    }

    /// Retrieves the resource index for a given resource name.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource name is not found.
    pub(crate) fn get_resource_offset<T: ByteOrder>(image: &Image, name: &str) -> Result<usize> {
        let header = image.header();
        let table_length = header.table_length();
        if table_length == 0 {
            return Err(InvalidIndex(0));
        }

        let hash = usize::try_from(hash_str(name, HASH_MULTIPLIER))?;
        let redirect_index = hash % table_length;
        let redirect_offset = Self::get_redirect_offset::<T>(image, redirect_index)?;
        let resource_index = match redirect_offset.cmp(&0) {
            std::cmp::Ordering::Less => usize::try_from(-1 - i64::from(redirect_offset))?,
            std::cmp::Ordering::Greater => {
                let seed = u32::try_from(redirect_offset)?;
                usize::try_from(hash_str(name, seed))? % table_length
            }
            std::cmp::Ordering::Equal => redirect_index,
        };

        // Validate that the resource exists by checking if we can get valid attributes
        let attribute_offset = Self::get_attribute_offset::<T>(image, resource_index)?;
        let attributes = Self::get_attributes(image, attribute_offset)?;
        if attributes.is_empty() {
            return Err(InvalidIndex(resource_index));
        }

        // Reconstruct the resource name from attributes and validate
        let module = Self::get_optional_string(image, attributes.module_offset())?;
        let parent = Self::get_optional_string(image, attributes.parent_offset())?;
        let base = Self::get_optional_string(image, attributes.base_offset())?;
        let extension = Self::get_optional_string(image, attributes.extension_offset())?;

        let reconstructed_name = build_full_name(&module, &parent, &base, &extension);

        if reconstructed_name == name {
            Ok(resource_index)
        } else {
            Err(InvalidIndex(resource_index))
        }
    }

    /// Retrieves the attribute offset for the given redirect index. Returns the offset into the
    /// attribute data section.
    ///
    /// # Errors
    ///
    /// Returns an error if the redirect index is out of bounds.
    pub(crate) fn get_attribute_offset<T: ByteOrder>(image: &Image, index: usize) -> Result<usize> {
        let header = image.header();
        if index >= header.table_length() {
            return Err(InvalidIndex(index));
        }
        let attribute_offset = header.attribute_offsets();
        let Some(byte_offset) = index.checked_mul(KEY_SIZE) else {
            return Err(InvalidIndex(index));
        };
        let Some(attribute_offset_index) = attribute_offset.checked_add(byte_offset) else {
            return Err(InvalidIndex(index));
        };
        let Some(end) = attribute_offset_index.checked_add(KEY_SIZE) else {
            return Err(InvalidIndex(attribute_offset_index));
        };
        let byte_source = image.byte_source();
        let attribute_offset_bytes = byte_source.get_bytes(attribute_offset_index..end)?;
        let attribute_index = usize::try_from(T::read_u32(&attribute_offset_bytes))?;
        Ok(attribute_index)
    }

    /// Retrieves the attributes for a resource at the given offset in the attribute data section.
    ///
    /// # Errors
    ///
    /// Returns an error if the offset is out of bounds or if there is an issue reading the
    /// attributes.
    pub(crate) fn get_attributes(image: &Image, attribute_offset: usize) -> Result<Attributes> {
        let byte_source = image.byte_source();
        let header = image.header();
        let attribute_data_offset = header.attribute_data_offset();
        let Some(offset) = attribute_data_offset.checked_add(attribute_offset) else {
            return Err(InvalidIndex(attribute_offset));
        };
        let limit = header.strings_offset().min(byte_source.len()?);
        Attributes::from_bytes(byte_source, offset, limit)
    }

    /// Retrieves a string from the strings table, returning an empty string when `offset == 0`.
    pub(crate) fn get_optional_string(image: &'_ Image, offset: usize) -> Result<Cow<'_, str>> {
        if offset == 0 {
            return Ok(Cow::Borrowed(""));
        }
        Self::get_string(image, offset)
    }

    /// Retrieves a string from the strings table at the given index.
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or if there is an issue reading the string.
    pub(crate) fn get_string(image: &'_ Image, index: usize) -> Result<Cow<'_, str>> {
        let header = image.header();
        let strings_offset = header.strings_offset();
        let Some(string_offset) = strings_offset.checked_add(index) else {
            return Err(InvalidIndex(index));
        };
        let byte_source = image.byte_source();
        let bytes = byte_source.get_bytes_to_null(string_offset)?;

        match &bytes {
            Cow::Borrowed(borrowed_bytes) => match std::str::from_utf8(borrowed_bytes) {
                Ok(value) => Ok(Cow::Borrowed(value)),
                Err(_) => Ok(Cow::Owned(
                    String::from_utf8_lossy(borrowed_bytes).into_owned(),
                )),
            },
            Cow::Owned(owned_bytes) => match std::str::from_utf8(owned_bytes) {
                Ok(value) => Ok(Cow::Owned(value.to_string())),
                Err(_) => Ok(Cow::Owned(
                    String::from_utf8_lossy(owned_bytes).into_owned(),
                )),
            },
        }
    }

    /// Retrieves resource data from the data section for the specified attributes, transparently
    /// decompressing `OpenJDK` compressed resources (`zip` / `0xCAFEFAFA`).
    ///
    /// # Errors
    ///
    /// Returns an error if the data range is out of bounds or decompression fails.
    pub(crate) fn get_data<'a>(image: &'a Image, attributes: &Attributes) -> Result<Cow<'a, [u8]>> {
        let header = image.header();
        let data_offset = header.data_offset();
        let offset = data_offset
            .checked_add(attributes.offset())
            .ok_or_else(|| InvalidIndex(attributes.offset()))?;
        let byte_source = image.byte_source();

        if attributes.compressed_size() == 0 {
            let length = attributes.uncompressed_size();
            let Some(end) = offset.checked_add(length) else {
                return Err(InvalidIndex(offset));
            };
            let bytes = byte_source.get_bytes(offset..end)?;
            return Ok(bytes);
        }

        let length = attributes.compressed_size();
        let Some(end) = offset.checked_add(length) else {
            return Err(InvalidIndex(offset));
        };
        let compressed_bytes = byte_source.get_bytes(offset..end)?;
        let decompressed = compression::decompress_resource(
            image.endian(),
            &compressed_bytes,
            attributes.uncompressed_size(),
            |str_offset| Self::get_string(image, str_offset),
        )?;
        Ok(Cow::Owned(decompressed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::test_utils::{
        CLASS_DATA, EXT_NAME, MODULE_INFO_NAME, STRING_NAME, write_standard_big_endian_image,
    };
    use byteorder::BigEndian;

    #[test]
    fn test_hash() {
        assert_eq!(hash_str("a", 0), 97);
        assert_eq!(hash_str("a", 42), 704_660_095);
        assert_eq!(hash_str("42", 0), 872_436_206);
        assert_eq!(hash_str("Hello, World!", 0), 530_056_657);
    }

    #[test]
    fn test_mutf8_encoding_and_hashing() {
        assert_eq!(mutf8_encode("java/lang/Object"), b"java/lang/Object");
        // NUL becomes 0xC0 0x80
        assert_eq!(mutf8_encode("\0"), vec![0xC0, 0x80]);
        // 2-byte BMP character (é = U+00E9)
        assert_eq!(mutf8_encode("é"), vec![0xC3, 0xA9]);
        // 3-byte BMP character (€ = U+20AC)
        assert_eq!(mutf8_encode("€"), vec![0xE2, 0x82, 0xAC]);
        // Supplementary character (😀 = U+1F600 -> UTF-16 surrogates 0xD83D 0xDE00)
        assert_eq!(mutf8_encode("😀"), vec![0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80]);
        assert_ne!(hash_str("é", HASH_MULTIPLIER), 0);
    }

    #[test]
    fn test_index_accessors() -> Result<()> {
        let temp_file = write_standard_big_endian_image()?;
        let image = Image::from_file(temp_file.path())?;

        assert_eq!(
            Index::get_resource_offset::<BigEndian>(&image, MODULE_INFO_NAME)?,
            0
        );
        assert_eq!(
            Index::get_resource_offset::<BigEndian>(&image, EXT_NAME)?,
            1
        );
        assert_eq!(
            Index::get_resource_offset::<BigEndian>(&image, STRING_NAME)?,
            2
        );

        let attribute_offset = Index::get_attribute_offset::<BigEndian>(&image, 2)?;
        let attributes = Index::get_attributes(&image, attribute_offset)?;
        assert_eq!(attributes.offset(), 25);
        assert_eq!(
            Index::get_string(&image, attributes.base_offset())?,
            "String"
        );
        assert_eq!(&*Index::get_data(&image, &attributes)?, CLASS_DATA);
        Ok(())
    }

    #[test]
    fn test_index_accessors_reject_out_of_bounds_indexes() -> Result<()> {
        let temp_file = write_standard_big_endian_image()?;
        let image = Image::from_file(temp_file.path())?;
        assert!(matches!(
            Index::get_attribute_offset::<BigEndian>(&image, 1_000),
            Err(InvalidIndex(_))
        ));
        Ok(())
    }

    #[test]
    fn test_get_data_returns_compression_error_for_malformed_compressed_resource() {
        let temp_file = write_standard_big_endian_image().expect("image should be written");
        let image = Image::from_file(temp_file.path()).expect("image should load");
        let bytes = [48, 1, 56, 1, 0];
        let byte_source = crate::byte_source::ByteSource::Bytes(bytes.to_vec());
        let attributes =
            Attributes::from_bytes(&byte_source, 0, bytes.len()).expect("attributes should parse");
        let error = Index::get_data(&image, &attributes).expect_err("compressed data should fail");

        assert!(matches!(error, Error::Compression(_)));
    }
}
