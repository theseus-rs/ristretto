//! `JImage` resource compression and decompression (`OpenJDK` `ZipDecompressor` format).
//!
//! `OpenJDK` `jlink` compresses individual `JImage` resources by prepending a 29-byte
//! `CompressedResourceHeader` encoded in the image's byte order before the compressed payload:
//!
//! ```text
//! ┌──────────────────────────┬────────┬──────┬──────────────────────────────────────────┐
//! │ Field                    │ Offset │ Size │ Description                              │
//! ├──────────────────────────┼────────┼──────┼──────────────────────────────────────────┤
//! │ magic                    │ 0      │ 4    │ 0xCAFEFAFA in image byte order           │
//! │ compressed_size          │ 4      │ 8    │ Length of compressed payload (bytes)     │
//! │ uncompressed_size        │ 12     │ 8    │ Length after this decompression step     │
//! │ decompressor_name_offset │ 20     │ 4    │ Strings table offset (e.g. "zip")        │
//! │ content_offset           │ 24     │ 4    │ Unused / -1 (0xFFFFFFFF)                 │
//! │ is_terminal              │ 28     │ 1    │ 1 if final decompressor layer, else 0    │
//! └──────────────────────────┴────────┴──────┴──────────────────────────────────────────┘
//! ```

use crate::{Endian, Error, Result};
use byteorder::{BigEndian, ByteOrder, LittleEndian};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::borrow::Cow;
use std::io::{Read, Write};

/// Magic number identifying an `OpenJDK` `CompressedResourceHeader` (`0xCAFEFAFA`).
pub(crate) const COMPRESSED_HEADER_MAGIC: u32 = 0xCAFE_FAFA;
/// Size in bytes of an `OpenJDK` `CompressedResourceHeader`.
pub(crate) const COMPRESSED_HEADER_SIZE: usize = 29;
/// Decompressor plugin name for zlib/DEFLATE compression in `OpenJDK` `JImage`.
pub(crate) const ZIP_DECOMPRESSOR_NAME: &str = "zip";
/// Maximum recursion depth for stacked `CompressedResourceHeader` layers.
const MAX_DECOMPRESS_LAYERS: usize = 16;
/// Maximum allowed decompressed byte length for a single `JImage` resource layer (64 MiB).
const MAX_DECOMPRESSED_SIZE: usize = 64 * 1024 * 1024;
/// Upper bound on upfront allocation before reading decompressed bytes.
const MAX_INITIAL_DECOMPRESS_CAPACITY: usize = 64 * 1024;

/// Compression strategy for resources written to a `JImage`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Compression {
    /// Store resources uncompressed (matching `OpenJDK` `jlink` default).
    #[default]
    None,
    /// Compress resources using `OpenJDK`'s `zip` (zlib/DEFLATE) resource format with the given
    /// compression level (`0..=9`).
    Zip(u32),
}

impl Compression {
    /// Default `OpenJDK` `jlink` ZIP compression level (`zip-6`).
    pub const ZIP_DEFAULT: Self = Self::Zip(6);

    /// Creates a [`Compression::Zip`] configuration after validating `level` is in `0..=9`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidCompressionLevel`] if `level > 9`.
    pub fn zip(level: u32) -> Result<Self> {
        if level > 9 {
            return Err(Error::InvalidCompressionLevel(level));
        }
        Ok(Self::Zip(level))
    }

    /// Validates that the compression configuration is valid.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidCompressionLevel`] if `self` is [`Compression::Zip`] with a level
    /// greater than `9`.
    pub(crate) fn validate(self) -> Result<()> {
        if let Self::Zip(level) = self
            && level > 9
        {
            return Err(Error::InvalidCompressionLevel(level));
        }
        Ok(())
    }
}

/// Parsed 29-byte `OpenJDK` `CompressedResourceHeader`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CompressedResourceHeader {
    /// Length of the compressed payload immediately following this header.
    pub(crate) compressed_size: u64,
    /// Uncompressed length produced by this decompression step.
    pub(crate) uncompressed_size: u64,
    /// Offset in the `JImage` strings table of the decompressor plugin name (e.g. `"zip"`).
    pub(crate) decompressor_name_offset: u32,
    /// Whether this decompression layer yields the final uncompressed resource bytes.
    pub(crate) is_terminal: bool,
}

impl CompressedResourceHeader {
    /// Encodes this header into 29 bytes using the specified `endian`.
    pub(crate) fn to_bytes(self, endian: Endian) -> [u8; COMPRESSED_HEADER_SIZE] {
        match endian {
            Endian::Little => self.to_bytes_with::<LittleEndian>(),
            Endian::Big => self.to_bytes_with::<BigEndian>(),
        }
    }

    fn to_bytes_with<T: ByteOrder>(self) -> [u8; COMPRESSED_HEADER_SIZE] {
        let mut buf = [0u8; COMPRESSED_HEADER_SIZE];
        T::write_u32(&mut buf[0..4], COMPRESSED_HEADER_MAGIC);
        T::write_u64(&mut buf[4..12], self.compressed_size);
        T::write_u64(&mut buf[12..20], self.uncompressed_size);
        T::write_u32(&mut buf[20..24], self.decompressor_name_offset);
        T::write_i32(&mut buf[24..28], -1);
        buf[28] = u8::from(self.is_terminal);
        buf
    }

    /// Attempts to read a `CompressedResourceHeader` from the start of `bytes`.
    ///
    /// Returns `Ok(None)` if `bytes` is shorter than 29 bytes or does not begin with
    /// `0xCAFEFAFA` in `endian` byte order.
    pub(crate) fn read_from(endian: Endian, bytes: &[u8]) -> Result<Option<Self>> {
        if bytes.len() < COMPRESSED_HEADER_SIZE {
            return Ok(None);
        }
        match endian {
            Endian::Little => Self::read_from_with::<LittleEndian>(bytes),
            Endian::Big => Self::read_from_with::<BigEndian>(bytes),
        }
    }

    fn read_from_with<T: ByteOrder>(bytes: &[u8]) -> Result<Option<Self>> {
        let header = bytes.get(..COMPRESSED_HEADER_SIZE).ok_or_else(|| {
            Error::Compression("truncated compressed resource header".to_string())
        })?;
        let magic = T::read_u32(
            header
                .get(0..4)
                .ok_or_else(|| Error::Compression("missing magic".to_string()))?,
        );
        if magic != COMPRESSED_HEADER_MAGIC {
            return Ok(None);
        }
        let compressed_size = T::read_u64(
            header
                .get(4..12)
                .ok_or_else(|| Error::Compression("missing compressed size".to_string()))?,
        );
        let uncompressed_size = T::read_u64(
            header
                .get(12..20)
                .ok_or_else(|| Error::Compression("missing uncompressed size".to_string()))?,
        );
        let raw_name_offset = T::read_i32(
            header
                .get(20..24)
                .ok_or_else(|| Error::Compression("missing decompressor offset".to_string()))?,
        );
        let decompressor_name_offset = u32::try_from(raw_name_offset).map_err(|_| {
            Error::Compression(format!("negative decompressor offset: {raw_name_offset}"))
        })?;
        let terminal_byte = header
            .get(28)
            .copied()
            .ok_or_else(|| Error::Compression("missing terminal flag".to_string()))?;
        Ok(Some(Self {
            compressed_size,
            uncompressed_size,
            decompressor_name_offset,
            is_terminal: terminal_byte == 1,
        }))
    }
}

/// Compresses `data` into an `OpenJDK` `zip`-compressed resource payload prefixed with a
/// 29-byte [`CompressedResourceHeader`].
///
/// # Errors
///
/// Returns an error if `level > 9`, compression fails, or sizes cannot be represented.
pub(crate) fn compress_zip_resource(
    data: &[u8],
    level: u32,
    endian: Endian,
    zip_name_offset: u32,
) -> Result<Vec<u8>> {
    if level > 9 {
        return Err(Error::InvalidCompressionLevel(level));
    }
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(data.len()),
        flate2::Compression::new(level),
    );
    encoder.write_all(data)?;
    let deflated = encoder.finish()?;

    let header = CompressedResourceHeader {
        compressed_size: u64::try_from(deflated.len())?,
        uncompressed_size: u64::try_from(data.len())?,
        decompressor_name_offset: zip_name_offset,
        is_terminal: true,
    };
    let header_bytes = header.to_bytes(endian);
    let mut out = Vec::with_capacity(COMPRESSED_HEADER_SIZE + deflated.len());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(&deflated);
    Ok(out)
}

/// Decompresses a `JImage` compressed resource blob using the `OpenJDK` `Decompressor` protocol.
///
/// `get_string` resolves string offsets in the `JImage` strings table.
///
/// # Errors
///
/// Returns an error if the header is missing/malformed, the decompressor plugin is unsupported,
/// zlib inflation fails, or the inflated byte length does not match the declared size.
pub(crate) fn decompress_resource<'a, F>(
    endian: Endian,
    raw: &[u8],
    expected_uncompressed_size: usize,
    mut get_string: F,
) -> Result<Vec<u8>>
where
    F: FnMut(usize) -> Result<Cow<'a, str>>,
{
    let Some(first_header) = CompressedResourceHeader::read_from(endian, raw)? else {
        return Err(Error::Compression(
            "compressed resource missing 0xCAFEFAFA header".to_string(),
        ));
    };

    let mut current = decompress_layer(raw, first_header, &mut get_string)?;
    let mut layers = 1usize;

    while let Some(header) = CompressedResourceHeader::read_from(endian, &current)? {
        if layers >= MAX_DECOMPRESS_LAYERS {
            return Err(Error::Compression(
                "exceeded maximum compressed resource layer depth".to_string(),
            ));
        }
        current = decompress_layer(&current, header, &mut get_string)?;
        layers += 1;
    }

    if current.len() != expected_uncompressed_size {
        return Err(Error::Compression(format!(
            "decompressed resource size mismatch: expected {expected_uncompressed_size}, actual {}",
            current.len()
        )));
    }

    Ok(current)
}

fn decompress_layer<'a, F>(
    input: &[u8],
    header: CompressedResourceHeader,
    get_string: &mut F,
) -> Result<Vec<u8>>
where
    F: FnMut(usize) -> Result<Cow<'a, str>>,
{
    let name_offset = usize::try_from(header.decompressor_name_offset)?;
    let plugin_name = get_string(name_offset)?;
    if plugin_name.as_ref() != ZIP_DECOMPRESSOR_NAME {
        return Err(Error::UnsupportedDecompressor(plugin_name.into_owned()));
    }

    let expected_len = usize::try_from(header.uncompressed_size)?;
    if expected_len > MAX_DECOMPRESSED_SIZE {
        return Err(Error::Compression(format!(
            "declared uncompressed size {expected_len} exceeds maximum allowed size {MAX_DECOMPRESSED_SIZE}"
        )));
    }
    let payload = input
        .get(COMPRESSED_HEADER_SIZE..)
        .ok_or_else(|| Error::Compression("truncated compressed resource payload".to_string()))?;

    let max_read = u64::try_from(expected_len)?.saturating_add(1);
    let mut decoder = ZlibDecoder::new(payload).take(max_read);
    let mut out = Vec::with_capacity(expected_len.min(MAX_INITIAL_DECOMPRESS_CAPACITY));
    decoder
        .read_to_end(&mut out)
        .map_err(|error| Error::Compression(format!("zlib decompression failed: {error}")))?;

    if out.len() != expected_len {
        return Err(Error::Compression(format!(
            "Resource content size mismatch: expected {expected_len}, actual {}",
            out.len()
        )));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compression_validation() {
        assert_eq!(Compression::default(), Compression::None);
        assert_eq!(Compression::ZIP_DEFAULT, Compression::Zip(6));
        assert!(Compression::zip(0).is_ok());
        assert!(Compression::zip(9).is_ok());
        assert!(matches!(
            Compression::zip(10),
            Err(Error::InvalidCompressionLevel(10))
        ));
        assert!(matches!(
            Compression::Zip(42).validate(),
            Err(Error::InvalidCompressionLevel(42))
        ));
    }

    #[test]
    fn test_compressed_resource_header_round_trip() -> Result<()> {
        let header = CompressedResourceHeader {
            compressed_size: 517,
            uncompressed_size: 1094,
            decompressor_name_offset: 7,
            is_terminal: true,
        };
        for endian in [Endian::Little, Endian::Big] {
            let bytes = header.to_bytes(endian);
            assert_eq!(bytes.len(), COMPRESSED_HEADER_SIZE);
            let parsed = CompressedResourceHeader::read_from(endian, &bytes)?;
            assert_eq!(parsed, Some(header));
        }
        assert_eq!(
            CompressedResourceHeader::read_from(Endian::Little, &[0u8; 10])?,
            None
        );
        assert_eq!(
            CompressedResourceHeader::read_from(Endian::Little, &[0u8; 29])?,
            None
        );
        Ok(())
    }

    #[test]
    fn test_compress_and_decompress_zip_round_trip() -> Result<()> {
        let original = b"The quick brown fox jumps over the lazy dog. ".repeat(32);
        for endian in [Endian::Little, Endian::Big] {
            let compressed = compress_zip_resource(&original, 6, endian, 7)?;
            assert!(compressed.len() < original.len());
            let decompressed = decompress_resource(endian, &compressed, original.len(), |off| {
                assert_eq!(off, 7);
                Ok(Cow::Borrowed(ZIP_DECOMPRESSOR_NAME))
            })?;
            assert_eq!(decompressed, original);
        }
        Ok(())
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "matches decompress_resource get_string callback signature"
    )]
    fn zip_plugin_name(_offset: usize) -> Result<Cow<'static, str>> {
        Ok(Cow::Borrowed(ZIP_DECOMPRESSOR_NAME))
    }

    #[test]
    fn test_decompress_rejects_unknown_plugin_and_bad_header() -> Result<()> {
        let compressed = compress_zip_resource(b"hello world", 6, Endian::Little, 7)?;
        let err = decompress_resource(Endian::Little, &compressed, 11, |_| {
            Ok(Cow::Borrowed("compact-cp"))
        })
        .expect_err("unknown plugin should fail");
        assert!(matches!(err, Error::UnsupportedDecompressor(name) if name == "compact-cp"));

        let bad = decompress_resource(Endian::Little, b"not-a-header", 12, zip_plugin_name)
            .expect_err("missing header should fail");
        assert!(matches!(bad, Error::Compression(_)));

        let wrong_size = decompress_resource(Endian::Little, &compressed, 999, zip_plugin_name)
            .expect_err("size mismatch should fail");
        assert!(matches!(wrong_size, Error::Compression(_)));

        let forged_header = CompressedResourceHeader {
            compressed_size: 4,
            uncompressed_size: u64::try_from(MAX_DECOMPRESSED_SIZE + 1)?,
            decompressor_name_offset: 7,
            is_terminal: true,
        };
        let mut forged = forged_header.to_bytes(Endian::Little).to_vec();
        forged.extend_from_slice(&[0x78, 0x9C, 0x03, 0x00]);
        let oversized = decompress_resource(Endian::Little, &forged, 0, zip_plugin_name)
            .expect_err("oversized declared uncompressed length should fail");
        assert!(matches!(oversized, Error::Compression(_)));
        Ok(())
    }

    #[test]
    fn test_compression_error_paths_and_stacked_layers() -> Result<()> {
        // Exercise Debug/Clone derives
        let comp = Compression::ZIP_DEFAULT;
        #[expect(clippy::clone_on_copy)]
        let comp_cloned = comp.clone();
        assert_eq!(comp_cloned, comp);
        assert_ne!(format!("{comp:?}"), "");

        for endian in [Endian::Little, Endian::Big] {
            // Invalid compression level in compress_zip_resource
            assert!(matches!(
                compress_zip_resource(b"data", 10, endian, 7),
                Err(Error::InvalidCompressionLevel(10))
            ));

            // Short and wrong-magic buffers for both endians
            assert_eq!(
                CompressedResourceHeader::read_from(endian, &[0u8; 4])?,
                None
            );
            assert_eq!(
                CompressedResourceHeader::read_from(endian, &[0u8; 29])?,
                None
            );

            // Direct truncated header check in read_from_with
            let trunc_err = match endian {
                Endian::Little => CompressedResourceHeader::read_from_with::<LittleEndian>(&[0; 4]),
                Endian::Big => CompressedResourceHeader::read_from_with::<BigEndian>(&[0; 4]),
            };
            assert!(matches!(trunc_err, Err(Error::Compression(_))));

            // Negative decompressor_name_offset (-1i32) in header
            let mut neg_hdr = CompressedResourceHeader {
                compressed_size: 0,
                uncompressed_size: 0,
                decompressor_name_offset: u32::MAX,
                is_terminal: false,
            }
            .to_bytes(endian);
            assert_eq!(neg_hdr[28], 0);
            let neg_err = CompressedResourceHeader::read_from(endian, &neg_hdr);
            assert!(matches!(neg_err, Err(Error::Compression(_))));
            neg_hdr[28] = 1;

            // Stacked compression: 2 valid layers decompress cleanly
            let original = b"stacked-layer-payload-0123456789";
            let layer1 = compress_zip_resource(original, 6, endian, 7)?;
            let layer2 = compress_zip_resource(&layer1, 6, endian, 7)?;
            let roundtrip = decompress_resource(endian, &layer2, original.len(), zip_plugin_name)?;
            assert_eq!(roundtrip, original);

            // Exceeding MAX_DECOMPRESS_LAYERS returns an error
            let mut deep = original.to_vec();
            for _ in 0..=MAX_DECOMPRESS_LAYERS {
                deep = compress_zip_resource(&deep, 1, endian, 7)?;
            }
            let deep_err = decompress_resource(endian, &deep, original.len(), zip_plugin_name);
            assert!(matches!(deep_err, Err(Error::Compression(_))));

            // Corrupt zlib stream fails inflation
            let corrupt_hdr = CompressedResourceHeader {
                compressed_size: 4,
                uncompressed_size: 16,
                decompressor_name_offset: 7,
                is_terminal: true,
            };
            #[expect(clippy::clone_on_copy)]
            let corrupt_hdr_cloned = corrupt_hdr.clone();
            assert_eq!(corrupt_hdr_cloned, corrupt_hdr);
            assert_ne!(format!("{corrupt_hdr:?}"), "");
            let mut corrupt = corrupt_hdr.to_bytes(endian).to_vec();
            corrupt.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
            let corrupt_err = decompress_resource(endian, &corrupt, 16, zip_plugin_name);
            assert!(matches!(corrupt_err, Err(Error::Compression(_))));

            // Valid zlib payload whose actual length differs from header.uncompressed_size
            let mut mismatch = compress_zip_resource(b"hello", 6, endian, 7)?;
            match endian {
                Endian::Little => LittleEndian::write_u64(&mut mismatch[12..20], 99),
                Endian::Big => BigEndian::write_u64(&mut mismatch[12..20], 99),
            }
            let mismatch_err = decompress_resource(endian, &mismatch, 99, zip_plugin_name);
            assert!(matches!(mismatch_err, Err(Error::Compression(_))));

            // Error from get_string callback propagates cleanly
            let cb_err = decompress_resource(endian, &layer1, original.len(), |off| {
                Err(Error::InvalidIndex(off))
            });
            assert!(matches!(cb_err, Err(Error::InvalidIndex(7))));
        }

        // Truncated input passed directly to decompress_layer
        let hdr = CompressedResourceHeader {
            compressed_size: 4,
            uncompressed_size: 4,
            decompressor_name_offset: 7,
            is_terminal: true,
        };
        let mut get_str = zip_plugin_name;
        assert!(matches!(
            decompress_layer(&[0u8; 4], hdr, &mut get_str),
            Err(Error::Compression(_))
        ));
        Ok(())
    }
}
