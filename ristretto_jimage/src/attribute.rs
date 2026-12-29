use crate::Error::InvalidAttributeData;
use crate::byte_source::ByteSource;
use crate::{Error, Result};

/// Represents the types of attributes in an Image file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttributeType {
    End,
    Module,
    Parent,
    Base,
    Extension,
    Offset,
    Compressed,
    Uncompressed,
    Count,
}

impl TryFrom<u8> for AttributeType {
    type Error = Error;

    /// Converts a `u8` to an `AttributeType`.
    ///
    /// # Errors
    ///
    /// Returns an `Error::InvalidAttributeType` if the value does not correspond to any
    /// `AttributeType`.
    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::End),
            1 => Ok(Self::Module),
            2 => Ok(Self::Parent),
            3 => Ok(Self::Base),
            4 => Ok(Self::Extension),
            5 => Ok(Self::Offset),
            6 => Ok(Self::Compressed),
            7 => Ok(Self::Uncompressed),
            8 => Ok(Self::Count),
            _ => Err(Error::InvalidAttributeType(value)),
        }
    }
}

/// Represents the attributes of a resource in an Image file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Attributes {
    /// The module offset.
    module_offset: usize,
    /// The parent offset.
    parent_offset: usize,
    /// The base offset.
    base_offset: usize,
    /// The extension offset.
    extension_offset: usize,
    /// The data offset.
    offset: usize,
    /// The compressed size.
    compressed_size: usize,
    /// The uncompressed size.
    uncompressed_size: usize,
}

impl Attributes {
    /// Creates a new `Attributes` record with explicit field values.
    #[must_use]
    pub(crate) fn new(
        module_offset: usize,
        parent_offset: usize,
        base_offset: usize,
        extension_offset: usize,
        offset: usize,
        compressed_size: usize,
        uncompressed_size: usize,
    ) -> Self {
        Self {
            module_offset,
            parent_offset,
            base_offset,
            extension_offset,
            offset,
            compressed_size,
            uncompressed_size,
        }
    }

    /// Encodes attributes into the compact `OpenJDK` `ImageLocation` wire format.
    ///
    /// Zero-valued attributes are omitted; each non-zero attribute is written as a 1-byte
    /// `(kind << 3) | (byte_len - 1)` tag followed by `byte_len` big-endian value bytes,
    /// terminated by a single `0x00` (`ATTRIBUTE_END`) byte.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(24);
        let fields: [(u8, u64); 7] = [
            (1, self.module_offset as u64),
            (2, self.parent_offset as u64),
            (3, self.base_offset as u64),
            (4, self.extension_offset as u64),
            (5, self.offset as u64),
            (6, self.compressed_size as u64),
            (7, self.uncompressed_size as u64),
        ];

        for (kind, value) in fields {
            if value == 0 {
                continue;
            }
            let leading_zeros = value.leading_zeros();
            let byte_index = (63 - leading_zeros) >> 3;
            #[expect(clippy::cast_possible_truncation)]
            let header = (kind << 3) | (byte_index as u8);
            bytes.push(header);
            for shift in (0..=byte_index).rev() {
                let byte = ((value >> (shift * 8)) & 0xFF) as u8;
                bytes.push(byte);
            }
        }
        bytes.push(0);
        bytes
    }

    /// Parses attributes directly from an encoded attributes slice.
    pub(crate) fn from_slice(bytes: &[u8], mut offset: usize) -> Result<Self> {
        let mut attributes = Self::default();
        while offset < bytes.len() {
            let Some(&data) = bytes.get(offset) else {
                return Err(InvalidAttributeData);
            };
            let attribute_type = AttributeType::try_from(data >> 3)?;
            if attribute_type == AttributeType::End {
                break;
            }

            let length = (data as usize & 0x7) + 1;
            let Some(next_offset) = offset.checked_add(1) else {
                return Err(InvalidAttributeData);
            };
            offset = next_offset;
            let Some(end) = offset.checked_add(length) else {
                return Err(InvalidAttributeData);
            };
            let Some(value_bytes) = bytes.get(offset..end) else {
                return Err(InvalidAttributeData);
            };
            let mut buffer = [0u8; 8];
            let Some(start) = buffer.len().checked_sub(value_bytes.len()) else {
                return Err(InvalidAttributeData);
            };
            let Some(target) = buffer.get_mut(start..) else {
                return Err(InvalidAttributeData);
            };
            target.copy_from_slice(value_bytes);
            let value = usize::try_from(u64::from_be_bytes(buffer))?;
            attributes.apply_attribute(attribute_type, value);
            offset = end;
        }
        Ok(attributes)
    }

    /// Parses attributes from a byte slice.
    pub fn from_bytes(byte_source: &ByteSource, mut offset: usize, limit: usize) -> Result<Self> {
        let mut attributes = Self {
            module_offset: 0,
            parent_offset: 0,
            base_offset: 0,
            extension_offset: 0,
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
        };

        while offset < limit {
            let Some(end) = offset.checked_add(1) else {
                return Err(InvalidAttributeData);
            };
            let bytes = byte_source.get_bytes(offset..end)?;
            let Some(data) = bytes.first().copied() else {
                return Err(InvalidAttributeData);
            };
            let attribute_type = AttributeType::try_from(data >> 3)?;
            if attribute_type == AttributeType::End {
                break;
            }

            let length = (data as usize & 0x7) + 1;
            offset += 1;
            let value = Self::read_value(byte_source, offset, length)?;
            attributes.apply_attribute(attribute_type, value);
            offset += length;
        }

        Ok(attributes)
    }

    /// Reads a multiple byte value from the byte source.
    #[inline]
    fn read_value(byte_source: &ByteSource, offset: usize, length: usize) -> Result<usize> {
        let Some(end) = offset.checked_add(length) else {
            return Err(InvalidAttributeData);
        };
        let bytes = byte_source.get_bytes(offset..end)?;
        let mut buffer = [0u8; 8];
        let Some(start) = 8usize.checked_sub(bytes.len()) else {
            return Err(InvalidAttributeData);
        };
        let Some(target) = buffer.get_mut(start..) else {
            return Err(InvalidAttributeData);
        };
        target.copy_from_slice(&bytes);
        let value = u64::from_be_bytes(buffer);
        let value = usize::try_from(value)?;
        Ok(value)
    }

    /// Applies an attribute value. Returns `false` when parsing should stop.
    #[inline]
    fn apply_attribute(&mut self, attribute_type: AttributeType, value: usize) -> bool {
        match attribute_type {
            AttributeType::End => false,
            AttributeType::Module => {
                self.module_offset = value;
                true
            }
            AttributeType::Parent => {
                self.parent_offset = value;
                true
            }
            AttributeType::Base => {
                self.base_offset = value;
                true
            }
            AttributeType::Extension => {
                self.extension_offset = value;
                true
            }
            AttributeType::Offset => {
                self.offset = value;
                true
            }
            AttributeType::Compressed => {
                self.compressed_size = value;
                true
            }
            AttributeType::Uncompressed => {
                self.uncompressed_size = value;
                true
            }
            AttributeType::Count => {
                // Count attribute is not used in this context.
                true
            }
        }
    }

    /// Returns `true` if all location identity attributes are zero (an empty sentinel entry).
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.module_offset == 0
            && self.parent_offset == 0
            && self.base_offset == 0
            && self.extension_offset == 0
    }

    /// Returns the module offset.
    pub fn module_offset(&self) -> usize {
        self.module_offset
    }

    /// Returns the parent offset.
    pub fn parent_offset(&self) -> usize {
        self.parent_offset
    }

    /// Returns the base offset.
    pub fn base_offset(&self) -> usize {
        self.base_offset
    }

    /// Returns the extension offset.
    pub fn extension_offset(&self) -> usize {
        self.extension_offset
    }

    /// Returns the data offset.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Returns the compressed size.
    pub fn compressed_size(&self) -> usize {
        self.compressed_size
    }

    /// Returns the uncompressed size.
    pub fn uncompressed_size(&self) -> usize {
        self.uncompressed_size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_attribute_type_conversion() -> Result<()> {
        assert_eq!(AttributeType::try_from(0)?, AttributeType::End);
        assert_eq!(AttributeType::try_from(1)?, AttributeType::Module);
        assert_eq!(AttributeType::try_from(2)?, AttributeType::Parent);
        assert_eq!(AttributeType::try_from(3)?, AttributeType::Base);
        assert_eq!(AttributeType::try_from(4)?, AttributeType::Extension);
        assert_eq!(AttributeType::try_from(5)?, AttributeType::Offset);
        assert_eq!(AttributeType::try_from(6)?, AttributeType::Compressed);
        assert_eq!(AttributeType::try_from(7)?, AttributeType::Uncompressed);
        assert_eq!(AttributeType::try_from(8)?, AttributeType::Count);
        assert!(matches!(
            AttributeType::try_from(9),
            Err(Error::InvalidAttributeType(9))
        ));
        Ok(())
    }

    #[test]
    fn test_attributes_from_bytes() -> Result<()> {
        let bytes = vec![
            9, 1, 191, 18, 7, 214, 127, 26, 7, 215, 162, 32, 1, 43, 6, 224, 205, 170, 57, 3, 160, 0,
        ];
        let parsed = Attributes::from_slice(&bytes, 0)?;
        assert_eq!(parsed.module_offset(), 447);
        assert_eq!(parsed.to_bytes(), bytes);
        let byte_source = ByteSource::Bytes(bytes);
        let attributes = Attributes::from_bytes(&byte_source, 0, byte_source.len()?)?;
        assert_eq!(attributes.module_offset(), 447);
        assert_eq!(attributes.parent_offset(), 513_663);
        assert_eq!(attributes.base_offset(), 513_954);
        assert_eq!(attributes.extension_offset(), 1);
        assert_eq!(attributes.offset(), 115_396_010);
        assert_eq!(attributes.compressed_size(), 0);
        assert_eq!(attributes.uncompressed_size(), 928);
        Ok(())
    }

    #[test]
    fn test_attributes_to_bytes_round_trip() -> Result<()> {
        let attrs = Attributes::new(7, 0, 42, 1, 1024, 546, 1094);
        let encoded = attrs.to_bytes();
        let decoded = Attributes::from_slice(&encoded, 0)?;
        assert_eq!(attrs, decoded);

        let empty = Attributes::default();
        assert!(empty.is_empty());
        assert_eq!(empty.to_bytes(), vec![0]);
        Ok(())
    }

    #[test]
    fn test_attributes_from_bytes_with_count_and_compressed_size() -> Result<()> {
        let bytes = vec![48, 3, 64, 1, 56, 7, 0];
        let byte_source = ByteSource::Bytes(bytes);
        let attributes = Attributes::from_bytes(&byte_source, 0, byte_source.len()?)?;
        assert_eq!(attributes.compressed_size(), 3);
        assert_eq!(attributes.uncompressed_size(), 7);
        Ok(())
    }

    #[test]
    fn test_apply_attribute() {
        let mut attributes = Attributes {
            module_offset: 0,
            parent_offset: 0,
            base_offset: 0,
            extension_offset: 0,
            offset: 0,
            compressed_size: 0,
            uncompressed_size: 0,
        };

        assert!(attributes.apply_attribute(AttributeType::Module, 1));
        assert!(attributes.apply_attribute(AttributeType::Parent, 2));
        assert!(attributes.apply_attribute(AttributeType::Base, 3));
        assert!(attributes.apply_attribute(AttributeType::Extension, 4));
        assert!(attributes.apply_attribute(AttributeType::Offset, 5));
        assert!(attributes.apply_attribute(AttributeType::Compressed, 6));
        assert!(attributes.apply_attribute(AttributeType::Uncompressed, 7));
        assert!(attributes.apply_attribute(AttributeType::Count, 8));
        assert!(!attributes.apply_attribute(AttributeType::End, 9));

        assert_eq!(attributes.module_offset(), 1);
        assert_eq!(attributes.parent_offset(), 2);
        assert_eq!(attributes.base_offset(), 3);
        assert_eq!(attributes.extension_offset(), 4);
        assert_eq!(attributes.offset(), 5);
        assert_eq!(attributes.compressed_size(), 6);
        assert_eq!(attributes.uncompressed_size(), 7);
    }

    #[test]
    fn test_read_value() -> Result<()> {
        let data = vec![0x01, 0x02, 0x03, 0x04];
        let byte_source = ByteSource::Bytes(data);
        assert_eq!(Attributes::read_value(&byte_source, 0, 1)?, 0x01);
        assert_eq!(Attributes::read_value(&byte_source, 0, 2)?, 0x0102);
        assert_eq!(Attributes::read_value(&byte_source, 0, 3)?, 0x01_0203);
        assert_eq!(Attributes::read_value(&byte_source, 0, 4)?, 0x0102_0304);
        assert!(matches!(
            Attributes::read_value(&byte_source, 2, usize::MAX),
            Err(InvalidAttributeData)
        ));
        Ok(())
    }

    #[test]
    fn test_truncated_slice_and_oversized_read_value() {
        // Module tag claiming 4-byte value, but only 1 byte follows
        assert!(matches!(
            Attributes::from_slice(&[(1 << 3) | 3, 0x01], 0),
            Err(InvalidAttributeData)
        ));
        // read_value with length > 8 bytes
        let byte_source = ByteSource::Bytes(vec![0u8; 10]);
        assert!(matches!(
            Attributes::read_value(&byte_source, 0, 9),
            Err(InvalidAttributeData)
        ));
    }
}
