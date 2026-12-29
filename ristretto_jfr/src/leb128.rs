//! JFR v2 binary LEB128 varint, primitive, and string encoding/decoding.
//!
//! JFR uses a 9-byte capped LEB128 encoding for 64-bit integers where bytes `0..8` carry
//! 7 payload bits plus a continuation bit (`0x80`) and the 9th byte carries the top 8 bits
//! verbatim without a continuation bit.

use crate::error::{Error, Result};

/// String encoding tag: `null` string reference.
pub const STRING_ENCODING_NULL: u8 = 0;
/// String encoding tag: empty string `""`.
pub const STRING_ENCODING_EMPTY: u8 = 1;
/// String encoding tag: constant-pool string reference (`u64` key).
pub const STRING_ENCODING_CONSTANT_POOL: u8 = 2;
/// String encoding tag: inline UTF-8 byte array.
pub const STRING_ENCODING_UTF8: u8 = 3;
/// String encoding tag: inline UTF-16 `char` array.
pub const STRING_ENCODING_CHAR_ARRAY: u8 = 4;
/// String encoding tag: inline Latin-1 (ISO-8859-1) byte array.
pub const STRING_ENCODING_LATIN1: u8 = 5;

/// Raw decoded JFR wire string prior to constant-pool resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawString {
    /// Wire tag `0`: null string.
    Null,
    /// Wire tag `1`: empty string `""`.
    Empty,
    /// Wire tag `2`: constant-pool reference ID into the `java.lang.String` pool.
    ConstantPoolRef(u64),
    /// Wire tags `3`, `4`, or `5`: inline string value.
    Inline(String),
}

impl RawString {
    /// Converts this raw string into an `Option<String>` when no constant-pool lookup is needed.
    #[must_use]
    pub fn into_inline(self) -> Option<String> {
        match self {
            Self::Null | Self::ConstantPoolRef(_) => None,
            Self::Empty => Some(String::new()),
            Self::Inline(s) => Some(s),
        }
    }
}

/// Cursor-based reader for binary JFR chunk payloads.
#[derive(Clone, Debug)]
pub struct BinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    /// Creates a new reader starting at offset `0`.
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Creates a new reader starting at `offset`.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if `offset > data.len()`.
    pub fn at(data: &'a [u8], offset: usize) -> Result<Self> {
        if offset > data.len() {
            return Err(Error::UnexpectedEof(format!(
                "offset {offset} exceeds buffer length {}",
                data.len()
            )));
        }
        Ok(Self { data, pos: offset })
    }

    /// Returns the current byte position.
    #[must_use]
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Sets the current byte position.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if `offset > data.len()`.
    pub fn set_position(&mut self, offset: usize) -> Result<()> {
        if offset > self.data.len() {
            return Err(Error::UnexpectedEof(format!(
                "seek offset {offset} exceeds buffer length {}",
                self.data.len()
            )));
        }
        self.pos = offset;
        Ok(())
    }

    /// Returns the number of unread bytes remaining.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Returns the underlying byte slice.
    #[must_use]
    pub fn as_slice(&self) -> &'a [u8] {
        self.data
    }

    /// Reads a single unsigned byte.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if no bytes remain.
    pub fn read_u8(&mut self) -> Result<u8> {
        let byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| Error::UnexpectedEof(format!("expected byte at offset {}", self.pos)))?;
        self.pos += 1;
        Ok(byte)
    }

    /// Reads a single signed byte.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if no bytes remain.
    pub fn read_i8(&mut self) -> Result<i8> {
        Ok(self.read_u8()?.cast_signed())
    }

    /// Reads a boolean (`0` is `false`, any non-zero byte is `true`).
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if no bytes remain.
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    /// Reads `len` raw bytes as a borrowed slice.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than `len` bytes remain.
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            Error::InvalidFormat(format!(
                "length overflow reading {len} bytes at {}",
                self.pos
            ))
        })?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            Error::UnexpectedEof(format!(
                "expected {len} bytes at offset {}, only {} available",
                self.pos,
                self.remaining()
            ))
        })?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads a big-endian 16-bit unsigned integer.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than 2 bytes remain.
    pub fn read_be_u16(&mut self) -> Result<u16> {
        let bytes = self.read_bytes(2)?;
        let arr: [u8; 2] = bytes
            .try_into()
            .map_err(|_| Error::UnexpectedEof("expected 2 bytes".to_string()))?;
        Ok(u16::from_be_bytes(arr))
    }

    /// Reads a big-endian 32-bit unsigned integer.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than 4 bytes remain.
    pub fn read_be_u32(&mut self) -> Result<u32> {
        let bytes = self.read_bytes(4)?;
        let arr: [u8; 4] = bytes
            .try_into()
            .map_err(|_| Error::UnexpectedEof("expected 4 bytes".to_string()))?;
        Ok(u32::from_be_bytes(arr))
    }

    /// Reads a big-endian 64-bit unsigned integer.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than 8 bytes remain.
    pub fn read_be_u64(&mut self) -> Result<u64> {
        let bytes = self.read_bytes(8)?;
        let arr: [u8; 8] = bytes
            .try_into()
            .map_err(|_| Error::UnexpectedEof("expected 8 bytes".to_string()))?;
        Ok(u64::from_be_bytes(arr))
    }

    /// Reads a big-endian IEEE-754 32-bit float.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than 4 bytes remain.
    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_be_u32()?))
    }

    /// Reads a big-endian IEEE-754 64-bit float.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] if fewer than 8 bytes remain.
    pub fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_be_u64()?))
    }

    /// Reads a JFR 9-byte capped LEB128 unsigned 64-bit integer.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_leb_u64(&mut self) -> Result<u64> {
        let mut result = 0u64;
        for shift in (0..56).step_by(7) {
            let byte = self.read_u8()?;
            result |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
        }
        let ninth = self.read_u8()?;
        result |= u64::from(ninth) << 56;
        Ok(result)
    }

    /// Reads an unsigned 64-bit integer using LEB128 when `compressed` is true, or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_u64(&mut self, compressed: bool) -> Result<u64> {
        if compressed {
            self.read_leb_u64()
        } else {
            self.read_be_u64()
        }
    }

    /// Reads a signed 64-bit integer using LEB128 when `compressed` is true, or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_i64(&mut self, compressed: bool) -> Result<i64> {
        Ok(self.read_u64(compressed)?.cast_signed())
    }

    /// Reads an unsigned 32-bit integer using LEB128 when `compressed` is true, or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] or [`Error::InvalidFormat`] on truncated/out-of-range input.
    pub fn read_u32(&mut self, compressed: bool) -> Result<u32> {
        if compressed {
            let value = self.read_leb_u64()?;
            #[expect(clippy::cast_possible_truncation)]
            Ok(value as u32)
        } else {
            self.read_be_u32()
        }
    }

    /// Reads a signed 32-bit integer using LEB128 when `compressed` is true, or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_i32(&mut self, compressed: bool) -> Result<i32> {
        Ok(self.read_u32(compressed)?.cast_signed())
    }

    /// Reads an unsigned 16-bit integer (Java `char`) using LEB128 when `compressed` is true,
    /// or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_u16(&mut self, compressed: bool) -> Result<u16> {
        if compressed {
            let value = self.read_leb_u64()?;
            #[expect(clippy::cast_possible_truncation)]
            Ok(value as u16)
        } else {
            self.read_be_u16()
        }
    }

    /// Reads a signed 16-bit integer (Java `short`) using LEB128 when `compressed` is true,
    /// or big-endian otherwise.
    ///
    /// # Errors
    /// Returns [`Error::UnexpectedEof`] on truncated input.
    pub fn read_i16(&mut self, compressed: bool) -> Result<i16> {
        Ok(self.read_u16(compressed)?.cast_signed())
    }

    /// Reads a JFR wire-encoded string supporting all 6 encoding tags (`0..=5`).
    ///
    /// # Errors
    /// Returns an error on unknown tag or truncated payload.
    pub fn read_string(&mut self, compressed: bool) -> Result<RawString> {
        let tag = self.read_u8()?;
        match tag {
            STRING_ENCODING_NULL => Ok(RawString::Null),
            STRING_ENCODING_EMPTY => Ok(RawString::Empty),
            STRING_ENCODING_CONSTANT_POOL => {
                let id = self.read_u64(compressed)?;
                Ok(RawString::ConstantPoolRef(id))
            }
            STRING_ENCODING_UTF8 => {
                let len = usize::try_from(self.read_u32(compressed)?).map_err(|_| {
                    Error::InvalidFormat("JFR UTF-8 string length exceeds usize".to_string())
                })?;
                let bytes = self.read_bytes(len)?;
                Ok(RawString::Inline(
                    String::from_utf8_lossy(bytes).into_owned(),
                ))
            }
            STRING_ENCODING_CHAR_ARRAY => {
                let len = usize::try_from(self.read_u32(compressed)?).map_err(|_| {
                    Error::InvalidFormat("JFR char[] string length exceeds usize".to_string())
                })?;
                if len > self.remaining() {
                    return Err(Error::UnexpectedEof(format!(
                        "JFR char[] length {len} exceeds remaining bytes {}",
                        self.remaining()
                    )));
                }
                let mut units = Vec::with_capacity(len.min(4096));
                for _ in 0..len {
                    units.push(self.read_u16(compressed)?);
                }
                Ok(RawString::Inline(String::from_utf16_lossy(&units)))
            }
            STRING_ENCODING_LATIN1 => {
                let len = usize::try_from(self.read_u32(compressed)?).map_err(|_| {
                    Error::InvalidFormat("JFR latin1 string length exceeds usize".to_string())
                })?;
                let bytes = self.read_bytes(len)?;
                Ok(RawString::Inline(
                    bytes.iter().map(|&b| char::from(b)).collect(),
                ))
            }
            other => Err(Error::InvalidFormat(format!(
                "unknown JFR string encoding tag {other} at offset {}",
                self.pos.saturating_sub(1)
            ))),
        }
    }
}

/// Encodes an unsigned 64-bit integer using JFR's 9-byte capped LEB128 encoding.
pub fn write_leb_u64(out: &mut Vec<u8>, mut value: u64) {
    for _ in 0..8 {
        if value < 0x80 {
            #[expect(clippy::cast_possible_truncation)]
            out.push(value as u8);
            return;
        }
        out.push(((value & 0x7F) as u8) | 0x80);
        value >>= 7;
    }
    #[expect(clippy::cast_possible_truncation)]
    out.push(value as u8);
}

/// Encodes a 64-bit unsigned integer respecting JFR's `compressed` mode.
pub fn write_u64(out: &mut Vec<u8>, value: u64, compressed: bool) {
    if compressed {
        write_leb_u64(out, value);
    } else {
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// Encodes a 64-bit signed integer respecting JFR's `compressed` mode.
pub fn write_i64(out: &mut Vec<u8>, value: i64, compressed: bool) {
    write_u64(out, value.cast_unsigned(), compressed);
}

/// Encodes a 32-bit unsigned integer respecting JFR's `compressed` mode.
pub fn write_u32(out: &mut Vec<u8>, value: u32, compressed: bool) {
    if compressed {
        write_leb_u64(out, u64::from(value));
    } else {
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// Encodes a 32-bit signed integer respecting JFR's `compressed` mode.
pub fn write_i32(out: &mut Vec<u8>, value: i32, compressed: bool) {
    write_u32(out, value.cast_unsigned(), compressed);
}

/// Computes the exact number of bytes required to LEB128-encode `value`.
#[must_use]
pub fn encoded_len_u64(mut value: u64) -> usize {
    for len in 1..=8 {
        if value < 0x80 {
            return len;
        }
        value >>= 7;
    }
    9
}

/// Writes a self-inclusive sized JFR record (`size || body`) respecting `compressed` mode.
pub fn write_sized_record(out: &mut Vec<u8>, body: &[u8], compressed: bool) {
    if !compressed {
        let total = u32::try_from(4 + body.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(body);
        return;
    }

    let body_len = body.len() as u64;
    let mut size_len = encoded_len_u64(body_len + 1);
    loop {
        let total = body_len + size_len as u64;
        let actual_len = encoded_len_u64(total);
        if actual_len == size_len {
            write_leb_u64(out, total);
            out.extend_from_slice(body);
            return;
        }
        size_len = actual_len;
    }
}

/// Writes an optional UTF-8 string in JFR wire format (`NULL`, `EMPTY`, or `UTF8`).
pub fn write_string(out: &mut Vec<u8>, value: Option<&str>, compressed: bool) {
    let Some(s) = value else {
        out.push(STRING_ENCODING_NULL);
        return;
    };
    if s.is_empty() {
        out.push(STRING_ENCODING_EMPTY);
        return;
    }
    out.push(STRING_ENCODING_UTF8);
    let bytes = s.as_bytes();
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    write_u32(out, len, compressed);
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_leb128_round_trip() {
        let values = [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            i64::MAX.cast_unsigned(),
            (-1i64).cast_unsigned(),
            (-42i64).cast_unsigned(),
            1u64 << 56,
            u64::MAX,
        ];
        for val in values {
            let mut buf = Vec::new();
            write_leb_u64(&mut buf, val);
            assert!(buf.len() <= 9);
            assert_eq!(buf.len(), encoded_len_u64(val));
            let mut reader = BinaryReader::new(&buf);
            assert_eq!(reader.read_leb_u64().ok(), Some(val));
            assert_eq!(reader.remaining(), 0);
        }
    }

    #[test]
    fn test_all_string_encodings() {
        let mut buf = Vec::new();
        // Null
        buf.push(STRING_ENCODING_NULL);
        // Empty
        buf.push(STRING_ENCODING_EMPTY);
        // CP ref
        buf.push(STRING_ENCODING_CONSTANT_POOL);
        write_leb_u64(&mut buf, 42);
        // UTF-8
        write_string(&mut buf, Some("hello 🌍"), true);
        // UTF-16 char array
        buf.push(STRING_ENCODING_CHAR_ARRAY);
        write_leb_u64(&mut buf, 2);
        write_leb_u64(&mut buf, u64::from(b'H'));
        write_leb_u64(&mut buf, u64::from(b'i'));
        // Latin-1
        buf.push(STRING_ENCODING_LATIN1);
        write_leb_u64(&mut buf, 2);
        buf.push(0xE9); // 'é'
        buf.push(b'!');

        let mut reader = BinaryReader::new(&buf);
        assert_eq!(reader.read_string(true).ok(), Some(RawString::Null));
        assert_eq!(reader.read_string(true).ok(), Some(RawString::Empty));
        assert_eq!(
            reader.read_string(true).ok(),
            Some(RawString::ConstantPoolRef(42))
        );
        assert_eq!(
            reader.read_string(true).ok(),
            Some(RawString::Inline("hello 🌍".to_string()))
        );
        assert_eq!(
            reader.read_string(true).ok(),
            Some(RawString::Inline("Hi".to_string()))
        );
        assert_eq!(
            reader.read_string(true).ok(),
            Some(RawString::Inline("é!".to_string()))
        );
        assert_eq!(reader.remaining(), 0);
    }

    #[test]
    #[expect(clippy::panic_in_result_fn, reason = "asserts decoded record fields")]
    fn record_fields_can_be_reread_from_their_saved_offsets() -> Result<()> {
        // A fixed-width record with a two-byte field followed by a four-byte field.
        let data = [0x00, 0xf1, 0x23, 0x00, 0x00, 0x04, 0x56];
        let mut reader = BinaryReader::at(&data, 1)?;
        assert_eq!(reader.as_slice(), data);
        assert_eq!(reader.read_u16(false)?, 0xf123);
        let offset = reader.position();
        assert_eq!(reader.read_u32(false)?, 0x456);
        assert_eq!(reader.remaining(), 0);
        assert!(matches!(reader.read_u8(), Err(Error::UnexpectedEof(_))));
        assert!(matches!(
            reader.set_position(data.len() + 1),
            Err(Error::UnexpectedEof(_))
        ));
        assert_eq!(reader.position(), data.len());
        reader.set_position(offset)?;
        assert!(matches!(reader.read_bytes(5), Err(Error::UnexpectedEof(_))));
        assert!(matches!(
            reader.read_bytes(usize::MAX),
            Err(Error::InvalidFormat(_))
        ));
        assert_eq!(reader.position(), offset);
        assert_eq!(reader.read_bytes(4)?, &[0, 0, 4, 0x56]);
        assert!(BinaryReader::at(&data, data.len()).is_ok());
        assert!(matches!(
            BinaryReader::at(&data, data.len() + 1),
            Err(Error::UnexpectedEof(_))
        ));
        Ok(())
    }

    #[test]
    #[expect(clippy::panic_in_result_fn, reason = "asserts decoded wire values")]
    fn uncompressed_strings_distinguish_pool_references_and_supplementary_text() -> Result<()> {
        // A char-array string containing one surrogate pair, a Latin-1 string, and a
        // pool reference whose identifier exceeds the range of a signed Java long.
        let bytes = [
            4, 0, 0, 0, 2, 0xd8, 0x3c, 0xdf, 0x0d, 5, 0, 0, 0, 2, 0xe9, 0xff, 2, 0xfe, 0, 0, 0, 0,
            0, 0, 1, 0, 1,
        ];
        let mut reader = BinaryReader::new(&bytes);
        assert_eq!(
            reader.read_string(false)?.into_inline().as_deref(),
            Some("🌍")
        );
        assert_eq!(
            reader.read_string(false)?.into_inline().as_deref(),
            Some("éÿ")
        );
        let reference = reader.read_string(false)?;
        assert_eq!(reference, RawString::ConstantPoolRef(0xfe00_0000_0000_0001));
        assert_eq!(reference.into_inline(), None);
        assert_eq!(reader.read_string(false)?.into_inline(), None);
        assert_eq!(
            reader.read_string(false)?.into_inline().as_deref(),
            Some("")
        );
        assert_eq!(reader.remaining(), 0);
        for incomplete in [&[3, 3, b'a'][..], &[4, 2, 65], &[5, 3, 0xff], &[2, 0x80]] {
            assert!(matches!(
                BinaryReader::new(incomplete).read_string(true),
                Err(Error::UnexpectedEof(_))
            ));
        }
        assert!(matches!(
            BinaryReader::new(&[99]).read_string(true),
            Err(Error::InvalidFormat(_))
        ));
        Ok(())
    }

    #[test]
    fn test_sized_record_boundaries() {
        for len in [0usize, 1, 125, 126, 127, 128, 16_380, 16_382, 16_384] {
            let body = vec![0x5Au8; len];
            for compressed in [true, false] {
                let mut buf = Vec::new();
                write_sized_record(&mut buf, &body, compressed);
                let mut reader = BinaryReader::new(&buf);
                let total = reader
                    .read_u32(compressed)
                    .ok()
                    .and_then(|v| usize::try_from(v).ok());
                assert_eq!(total, Some(buf.len()));
                assert_eq!(reader.remaining(), len);
            }
        }
    }
}
