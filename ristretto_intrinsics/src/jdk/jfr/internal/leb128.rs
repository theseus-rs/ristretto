//! JFR binary LEB128 varint and string encoding/decoding.
//!
//! JFR uses a 9-byte capped LEB128 encoding for 64-bit integers (matching `EventWriter` and
//! `RecordingInput.readEncodedLong`), where bytes `0..8` carry 7 payload bits plus a continuation
//! bit (`0x80`) and the 9th byte carries the remaining 8 high bits verbatim without a continuation
//! bit.

use ristretto_types::Error::InternalError;
use ristretto_types::Result;

/// String encoding tags defined by `jdk.jfr.internal.consumer.StringParser.Encoding`.
pub const STRING_ENCODING_NULL: u8 = 0;
pub const STRING_ENCODING_EMPTY: u8 = 1;
pub const STRING_ENCODING_CONSTANT_POOL: u8 = 2;
pub const STRING_ENCODING_UTF8: u8 = 3;
pub const STRING_ENCODING_CHAR_ARRAY: u8 = 4;
pub const STRING_ENCODING_LATIN1: u8 = 5;

/// Encodes an unsigned 64-bit integer using JFR's 9-byte capped LEB128 representation.
pub fn write_u64(out: &mut Vec<u8>, mut value: u64) {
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

/// Encodes a signed 64-bit integer using JFR's 9-byte capped LEB128 representation (raw bit pattern).
pub fn write_i64(out: &mut Vec<u8>, value: i64) {
    write_u64(out, value.cast_unsigned());
}

/// Encodes an unsigned 32-bit integer as JFR LEB128 (up to 5 bytes).
pub fn write_u32(out: &mut Vec<u8>, value: u32) {
    write_u64(out, u64::from(value));
}

/// Encodes a signed 32-bit integer as JFR LEB128 (zero-extended 32-bit bit pattern, matching
/// `EventWriter.putUncheckedInt` and `RecordingInput.readEncodedInt`).
pub fn write_i32(out: &mut Vec<u8>, value: i32) {
    write_u64(out, u64::from(value.cast_unsigned()));
}

/// Encodes a 28-bit unsigned integer into a fixed 4-byte padded LEB128 representation (matching
/// `EventWriter.makePaddedInt`), allowing later in-place patching without changing record length.
#[must_use]
pub fn encode_padded_u32(value: u32) -> [u8; 4] {
    [
        ((value & 0x7F) as u8) | 0x80,
        (((value >> 7) & 0x7F) as u8) | 0x80,
        (((value >> 14) & 0x7F) as u8) | 0x80,
        ((value >> 21) & 0x7F) as u8,
    ]
}

/// Writes a fixed 4-byte padded LEB128 value (supports values `0 ..= 0x0FFF_FFFF`).
pub fn write_padded_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&encode_padded_u32(value));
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

/// Writes a self-inclusive sized JFR event record: `leb128(total_size) || body`, where
/// `total_size == encoded_len(total_size) + body.len()`.
pub fn write_sized_record(out: &mut Vec<u8>, body: &[u8]) {
    let body_len = body.len() as u64;
    let mut size_len = encoded_len_u64(body_len + 1);
    loop {
        let total = body_len + size_len as u64;
        let actual_len = encoded_len_u64(total);
        if actual_len == size_len {
            write_u64(out, total);
            out.extend_from_slice(body);
            return;
        }
        size_len = actual_len;
    }
}

/// Writes an optional UTF-8 string in JFR wire format (`NULL`, `EMPTY`, or `UTF8_BYTE_ARRAY`).
pub fn write_string(out: &mut Vec<u8>, value: Option<&str>) {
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
    write_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Writes an integer or boolean field respecting JFR's `compressed` mode.
pub fn write_compressed_i64(out: &mut Vec<u8>, value: i64, compressed: bool) {
    if compressed {
        write_i64(out, value);
    } else {
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// Writes a 32-bit integer respecting JFR's `compressed` mode.
pub fn write_compressed_i32(out: &mut Vec<u8>, value: i32, compressed: bool) {
    if compressed {
        write_i32(out, value);
    } else {
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// Cursor-based JFR binary reader used for decoding `MetadataDescriptor` blobs and tests.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Creates a new reader over `data`.
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Returns the current byte offset.
    #[must_use]
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Reads a single byte.
    ///
    /// # Errors
    /// Returns an error on unexpected EOF.
    pub fn read_u8(&mut self) -> Result<u8> {
        let byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| InternalError("Unexpected EOF reading JFR byte".to_string()))?;
        self.pos += 1;
        Ok(byte)
    }

    /// Reads `len` raw bytes.
    ///
    /// # Errors
    /// Returns an error if fewer than `len` bytes remain.
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| InternalError("JFR slice length overflow".to_string()))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| InternalError("Unexpected EOF reading JFR bytes".to_string()))?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads a JFR 9-byte capped LEB128 unsigned 64-bit integer.
    ///
    /// # Errors
    /// Returns an error on unexpected EOF.
    pub fn read_u64(&mut self) -> Result<u64> {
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

    /// Reads a JFR LEB128 unsigned 32-bit integer.
    ///
    /// # Errors
    /// Returns an error on unexpected EOF or out-of-range value.
    pub fn read_u32(&mut self) -> Result<u32> {
        let value = self.read_u64()?;
        u32::try_from(value)
            .map_err(|_| InternalError(format!("JFR LEB128 value out of u32 range: {value}")))
    }

    /// Reads a JFR string encoded with any of the 6 `StringParser.Encoding` tags.
    ///
    /// # Errors
    /// Returns an error on unknown encoding tag or unexpected EOF.
    pub fn read_string(&mut self) -> Result<Option<String>> {
        let tag = self.read_u8()?;
        match tag {
            STRING_ENCODING_NULL => Ok(None),
            STRING_ENCODING_EMPTY => Ok(Some(String::new())),
            STRING_ENCODING_CONSTANT_POOL => {
                let _id = self.read_u64()?;
                Ok(None)
            }
            STRING_ENCODING_UTF8 => {
                let len = usize::try_from(self.read_u32()?)
                    .map_err(|_| InternalError("Invalid JFR UTF-8 length".to_string()))?;
                let bytes = self.read_bytes(len)?;
                Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
            }
            STRING_ENCODING_CHAR_ARRAY => {
                let len = usize::try_from(self.read_u32()?)
                    .map_err(|_| InternalError("Invalid JFR char[] length".to_string()))?;
                let mut units = Vec::with_capacity(len);
                for _ in 0..len {
                    let ch = self.read_u32()?;
                    #[expect(clippy::cast_possible_truncation)]
                    units.push(ch as u16);
                }
                Ok(Some(String::from_utf16_lossy(&units)))
            }
            STRING_ENCODING_LATIN1 => {
                let len = usize::try_from(self.read_u32()?)
                    .map_err(|_| InternalError("Invalid JFR latin1 length".to_string()))?;
                let bytes = self.read_bytes(len)?;
                Ok(Some(bytes.iter().map(|&b| char::from(b)).collect()))
            }
            other => Err(InternalError(format!(
                "Unknown JFR string encoding tag: {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_leb128_round_trip() -> Result<()> {
        let cases: &[u64] = &[
            0,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            i64::MAX.cast_unsigned(),
            u64::MAX,
            (-1i64).cast_unsigned(),
            (-42i64).cast_unsigned(),
            1u64 << 56,
            (1u64 << 63) | 0x1234_5678,
        ];
        for &val in cases {
            let mut buf = Vec::new();
            write_u64(&mut buf, val);
            assert!(buf.len() <= 9, "9-byte cap violated for {val:#x}");
            assert_eq!(buf.len(), encoded_len_u64(val));
            let mut reader = Reader::new(&buf);
            assert_eq!(reader.read_u64()?, val);
            assert_eq!(reader.position(), buf.len());
        }
        Ok(())
    }

    #[test]
    fn test_padded_u32_round_trip() -> Result<()> {
        for val in [0u32, 1, 127, 128, 65_535, 0x0FFF_FFFF] {
            let mut buf = Vec::new();
            write_padded_u32(&mut buf, val);
            assert_eq!(buf.len(), 4);
            let mut reader = Reader::new(&buf);
            assert_eq!(reader.read_u32()?, val);
            assert_eq!(reader.position(), 4);
        }
        Ok(())
    }

    #[test]
    fn test_sized_record_boundary() -> Result<()> {
        for body_len in [0usize, 1, 125, 126, 127, 128, 16_380, 16_382, 16_384] {
            let body = vec![0xAAu8; body_len];
            let mut out = Vec::new();
            write_sized_record(&mut out, &body);
            let mut reader = Reader::new(&out);
            let declared = usize::try_from(reader.read_u64()?)?;
            assert_eq!(declared, out.len());
            assert_eq!(out.len() - reader.position(), body_len);
        }
        Ok(())
    }

    #[test]
    fn test_string_encodings() -> Result<()> {
        let mut out = Vec::new();
        write_string(&mut out, None);
        write_string(&mut out, Some(""));
        write_string(&mut out, Some("hello world 🌍"));
        // Constant pool reference
        out.push(STRING_ENCODING_CONSTANT_POOL);
        write_u64(&mut out, 42);
        // Char array ("Hi")
        out.push(STRING_ENCODING_CHAR_ARRAY);
        write_u32(&mut out, 2);
        write_u32(&mut out, u32::from(b'H'));
        write_u32(&mut out, u32::from(b'i'));
        // Latin1 ("ab")
        out.push(STRING_ENCODING_LATIN1);
        write_u32(&mut out, 2);
        out.extend_from_slice(b"ab");
        // Unknown encoding tag
        out.push(99);

        let mut reader = Reader::new(&out);
        assert_eq!(reader.read_string()?, None);
        assert_eq!(reader.read_string()?, Some(String::new()));
        assert_eq!(reader.read_string()?, Some("hello world 🌍".to_string()));
        assert_eq!(reader.read_string()?, None);
        assert_eq!(reader.read_string()?, Some("Hi".to_string()));
        assert_eq!(reader.read_string()?, Some("ab".to_string()));
        assert!(reader.read_string().is_err());
        Ok(())
    }

    #[test]
    fn test_uncompressed_writes_and_reader_errors() {
        let mut out = Vec::new();
        write_compressed_i64(&mut out, 0x0102_0304_0506_0708, false);
        write_compressed_i32(&mut out, 0x0A0B_0C0D, false);
        assert_eq!(out.len(), 12);
        assert_eq!(
            out.get(0..8),
            Some(0x0102_0304_0506_0708i64.to_be_bytes().as_slice())
        );
        assert_eq!(
            out.get(8..12),
            Some(0x0A0B_0C0Di32.to_be_bytes().as_slice())
        );

        let mut empty = Reader::new(&[]);
        assert!(empty.read_u8().is_err());
        assert!(empty.read_bytes(1).is_err());
        assert!(empty.read_bytes(usize::MAX).is_err());

        // Value exceeding u32::MAX fails read_u32.
        let mut big = Vec::new();
        write_u64(&mut big, u64::from(u32::MAX) + 1);
        let mut big_reader = Reader::new(&big);
        assert!(big_reader.read_u32().is_err());
    }
}
