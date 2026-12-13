//! Character-set decoding for Java source files (`-encoding <charset>`).
//!
//! Supports the standard Java charsets (`UTF-8`, `US-ASCII`, `ISO-8859-1`, `UTF-16`, `UTF-16BE`,
//! `UTF-16LE`, and `windows-1252` / `Cp1252`) with zero external dependencies and `#![forbid(unsafe_code)]`.

use crate::error::{Error, Result};

/// Supported Java source file encodings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceEncoding {
    /// UTF-8 (strips optional leading UTF-8 BOM `\u{FEFF}`).
    Utf8,
    /// 7-bit US-ASCII (`0x00..=0x7F`; bytes >= `0x80` are unmappable).
    UsAscii,
    /// ISO-8859-1 / Latin-1 (direct `u8 -> char` mapping).
    Iso88591,
    /// UTF-16 with BOM detection (defaults to big-endian if no BOM, matching Java's `UTF-16`).
    Utf16,
    /// UTF-16 Big Endian.
    Utf16Be,
    /// UTF-16 Little Endian.
    Utf16Le,
    /// Windows-1252 / Cp1252.
    Windows1252,
}

/// Windows-1252 mapping for byte range `0x80..=0x9F` (`None` = undefined/unmappable).
const CP1252_HIGH: [Option<char>; 32] = [
    Some('\u{20AC}'), // 0x80
    None,             // 0x81
    Some('\u{201A}'), // 0x82
    Some('\u{0192}'), // 0x83
    Some('\u{201E}'), // 0x84
    Some('\u{2026}'), // 0x85
    Some('\u{2020}'), // 0x86
    Some('\u{2021}'), // 0x87
    Some('\u{02C6}'), // 0x88
    Some('\u{2030}'), // 0x89
    Some('\u{0160}'), // 0x8A
    Some('\u{2039}'), // 0x8B
    Some('\u{0152}'), // 0x8C
    None,             // 0x8D
    Some('\u{017D}'), // 0x8E
    None,             // 0x8F
    None,             // 0x90
    Some('\u{2018}'), // 0x91
    Some('\u{2019}'), // 0x92
    Some('\u{201C}'), // 0x93
    Some('\u{201D}'), // 0x94
    Some('\u{2022}'), // 0x95
    Some('\u{2013}'), // 0x96
    Some('\u{2014}'), // 0x97
    Some('\u{02DC}'), // 0x98
    Some('\u{2122}'), // 0x99
    Some('\u{0161}'), // 0x9A
    Some('\u{203A}'), // 0x9B
    Some('\u{0153}'), // 0x9C
    None,             // 0x9D
    Some('\u{017E}'), // 0x9E
    Some('\u{0178}'), // 0x9F
];

impl SourceEncoding {
    /// Parse a Java charset name (case-insensitive, matching standard JDK aliases).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] for unsupported charset names.
    pub fn parse(name: &str) -> Result<Self> {
        let normalized = name.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "utf-8" | "utf8" => Ok(Self::Utf8),
            "us-ascii" | "ascii" | "ansi_x3.4-1968" | "iso646-us" => Ok(Self::UsAscii),
            "iso-8859-1" | "iso8859-1" | "iso8859_1" | "iso_8859-1" | "latin1" | "l1" | "cp819" => {
                Ok(Self::Iso88591)
            }
            "utf-16" | "utf16" => Ok(Self::Utf16),
            "utf-16be" | "utf16be" | "unicodebigunmarked" => Ok(Self::Utf16Be),
            "utf-16le" | "utf16le" | "unicodelittleunmarked" => Ok(Self::Utf16Le),
            "windows-1252" | "cp1252" | "ms1252" => Ok(Self::Windows1252),
            _ => Err(Error::InvalidOption(format!(
                "unsupported encoding: {name}"
            ))),
        }
    }

    /// Decode `bytes` into a Rust UTF-8 [`String`], returning the byte offset of the first
    /// unmappable sequence on failure.
    ///
    /// # Errors
    ///
    /// Returns `Err((offset, message))` if `bytes` cannot be decoded in `self`.
    pub fn decode(self, bytes: &[u8]) -> std::result::Result<String, (usize, String)> {
        match self {
            Self::Utf8 => {
                let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                match std::str::from_utf8(slice) {
                    Ok(s) => Ok(s.to_owned()),
                    Err(e) => Err((
                        bytes.len() - slice.len() + e.valid_up_to(),
                        format!(
                            "unmappable character (0x{:02X}) for encoding UTF-8",
                            slice.get(e.valid_up_to()).copied().unwrap_or(0)
                        ),
                    )),
                }
            }
            Self::UsAscii => {
                if let Some((idx, &b)) = bytes.iter().enumerate().find(|&(_, &b)| b >= 0x80) {
                    return Err((
                        idx,
                        format!("unmappable character (0x{b:02X}) for encoding US-ASCII"),
                    ));
                }
                let mut out = String::with_capacity(bytes.len());
                for &b in bytes {
                    out.push(char::from(b));
                }
                Ok(out)
            }
            Self::Iso88591 => {
                let mut out = String::with_capacity(bytes.len());
                for &b in bytes {
                    out.push(char::from(b));
                }
                Ok(out)
            }
            Self::Windows1252 => {
                let mut out = String::with_capacity(bytes.len());
                for (idx, &b) in bytes.iter().enumerate() {
                    if (0x80..=0x9F).contains(&b) {
                        if let Some(Some(ch)) = CP1252_HIGH.get(usize::from(b - 0x80)) {
                            out.push(*ch);
                        } else {
                            return Err((
                                idx,
                                format!(
                                    "unmappable character (0x{b:02X}) for encoding windows-1252"
                                ),
                            ));
                        }
                    } else {
                        out.push(char::from(b));
                    }
                }
                Ok(out)
            }
            Self::Utf16 => decode_utf16(bytes, !bytes.starts_with(&[0xFF, 0xFE])),
            Self::Utf16Be => decode_utf16(bytes, true),
            Self::Utf16Le => decode_utf16(bytes, false),
        }
    }
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> std::result::Result<String, (usize, String)> {
    let enc_name = if big_endian { "UTF-16BE" } else { "UTF-16LE" };
    let bom = if big_endian {
        [0xFE, 0xFF]
    } else {
        [0xFF, 0xFE]
    };
    let body = bytes.strip_prefix(&bom).unwrap_or(bytes);
    let mut offset = bytes.len() - body.len();
    let (chunks, trailing) = body.as_chunks::<2>();
    let units = chunks.iter().map(|&pair| {
        if big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    });
    let mut out = String::with_capacity(chunks.len());
    for decoded in char::decode_utf16(units) {
        match decoded {
            Ok(ch) => {
                offset += 2 * ch.len_utf16();
                out.push(ch);
            }
            Err(e) => {
                return Err((
                    offset,
                    format!(
                        "unmappable UTF-16 surrogate (0x{:04X}) for encoding {enc_name}",
                        e.unpaired_surrogate()
                    ),
                ));
            }
        }
    }
    if !trailing.is_empty() {
        return Err((
            offset,
            format!("unmappable trailing byte for encoding {enc_name}"),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_all_supported_encodings() {
        assert_eq!(
            SourceEncoding::parse("ISO-8859-1")
                .unwrap()
                .decode(b"caf\xE9")
                .unwrap(),
            "caf\u{00E9}"
        );
        assert_eq!(
            SourceEncoding::parse("windows-1252")
                .unwrap()
                .decode(b"\x80100")
                .unwrap(),
            "\u{20AC}100"
        );
        assert_eq!(
            SourceEncoding::parse("UTF-16LE")
                .unwrap()
                .decode(&[0xFF, 0xFE, b'A', 0x00, 0xE9, 0x00])
                .unwrap(),
            "A\u{00E9}"
        );
        assert_eq!(
            SourceEncoding::parse("UTF-16BE")
                .unwrap()
                .decode(&[0x00, b'A', 0x00, 0xE9])
                .unwrap(),
            "A\u{00E9}"
        );
        assert!(
            SourceEncoding::parse("US-ASCII")
                .unwrap()
                .decode(b"caf\xE9")
                .is_err()
        );
        assert!(SourceEncoding::parse("NO-SUCH-CHARSET").is_err());
    }
}
