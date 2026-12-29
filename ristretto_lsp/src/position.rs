//! Coordinate conversions between `ristretto_compiler` byte offsets and LSP 3.17 positions,
//! plus portable `file://` URI <-> `PathBuf` helpers.

use lsp_types::{Position, Range, Uri};
use ristretto_compiler::{LineIndex, SourceFile, TextRange, TextSize};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Character offset encoding negotiated during LSP `initialize`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PositionEncoding {
    /// UTF-8 code units (byte offsets within a line).
    Utf8,
    /// UTF-16 code units (LSP 3.17 default and JS/CodeMirror native encoding).
    #[default]
    Utf16,
    /// UTF-32 code units (Unicode scalar values).
    Utf32,
}

impl PositionEncoding {
    /// Return the LSP `PositionEncodingKind` wire representation.
    #[must_use]
    pub const fn as_lsp_str(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
            Self::Utf32 => "utf-32",
        }
    }

    /// Negotiate a supported encoding from the client's `general.positionEncodings` preference list.
    #[must_use]
    pub fn negotiate(client_encodings: Option<&[lsp_types::PositionEncodingKind]>) -> Self {
        let Some(encodings) = client_encodings else {
            return Self::Utf16;
        };
        for enc in encodings {
            match enc.as_str() {
                "utf-16" => return Self::Utf16,
                "utf-8" => return Self::Utf8,
                "utf-32" => return Self::Utf32,
                _ => {}
            }
        }
        Self::Utf16
    }
}

/// Convert a byte offset in `file` to a 0-based LSP [`Position`].
#[must_use]
pub fn offset_to_position(
    file: &SourceFile,
    offset: TextSize,
    encoding: PositionEncoding,
) -> Position {
    offset_to_position_raw(file.text.as_str(), file.line_index(), offset, encoding)
}

/// Convert a byte offset using explicit source text and [`LineIndex`] to a 0-based LSP [`Position`].
#[must_use]
pub fn offset_to_position_raw(
    text: &str,
    line_index: &LineIndex,
    offset: TextSize,
    encoding: PositionEncoding,
) -> Position {
    let clamped = (offset as usize).min(text.len());
    let line_1based = line_index.line_number(u32::try_from(clamped).unwrap_or(u32::MAX));
    let line_start = line_index
        .line_range(text, line_1based)
        .map_or(0, |r| r.start as usize);
    let mut end = clamped;
    while end > line_start && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = text.get(line_start..end).unwrap_or("");
    let character = match encoding {
        PositionEncoding::Utf8 => slice.len(),
        PositionEncoding::Utf16 => slice.encode_utf16().count(),
        PositionEncoding::Utf32 => slice.chars().count(),
    };
    Position {
        line: line_1based.saturating_sub(1),
        character: u32::try_from(character).unwrap_or(u32::MAX),
    }
}

/// Convert a 0-based LSP [`Position`] to a byte offset in `file`.
#[must_use]
pub fn position_to_offset(
    file: &SourceFile,
    position: Position,
    encoding: PositionEncoding,
) -> TextSize {
    position_to_offset_raw(file.text.as_str(), file.line_index(), position, encoding)
}

/// Convert a 0-based LSP [`Position`] to a byte offset using raw source text and [`LineIndex`].
#[must_use]
pub fn position_to_offset_raw(
    text: &str,
    line_index: &LineIndex,
    position: Position,
    encoding: PositionEncoding,
) -> TextSize {
    let line_1based = position.line.saturating_add(1);
    let Some(line_range) = line_index.line_range(text, line_1based) else {
        return u32::try_from(text.len()).unwrap_or(u32::MAX);
    };
    let line_str = text
        .get(line_range.start as usize..line_range.end as usize)
        .unwrap_or("");
    let target = position.character as usize;
    let rel_bytes = match encoding {
        PositionEncoding::Utf8 => {
            let mut clamped = target.min(line_str.len());
            while clamped > 0 && !line_str.is_char_boundary(clamped) {
                clamped -= 1;
            }
            clamped
        }
        PositionEncoding::Utf16 => {
            let mut units = 0usize;
            let mut byte_pos = line_str.len();
            for (idx, ch) in line_str.char_indices() {
                if units >= target {
                    byte_pos = idx;
                    break;
                }
                units += ch.len_utf16();
            }
            byte_pos
        }
        PositionEncoding::Utf32 => line_str
            .char_indices()
            .nth(target)
            .map_or(line_str.len(), |(idx, _)| idx),
    };
    line_range
        .start
        .saturating_add(u32::try_from(rel_bytes).unwrap_or(0))
}

/// Convert a [`TextRange`] in `file` to an LSP [`Range`].
#[must_use]
pub fn text_range_to_lsp(file: &SourceFile, range: TextRange, encoding: PositionEncoding) -> Range {
    Range {
        start: offset_to_position(file, range.start, encoding),
        end: offset_to_position(file, range.end, encoding),
    }
}

/// Convert an LSP [`Range`] in `file` to a [`TextRange`].
#[must_use]
pub fn lsp_range_to_text(file: &SourceFile, range: Range, encoding: PositionEncoding) -> TextRange {
    let start = position_to_offset(file, range.start, encoding);
    let end = position_to_offset(file, range.end, encoding).max(start);
    TextRange::new(start, end)
}

/// Convert a `file://` (or virtual) LSP [`Uri`] into a normalized [`PathBuf`].
#[must_use]
pub fn uri_to_path(uri: &Uri) -> PathBuf {
    let raw = uri.as_str();
    let stripped = raw
        .strip_prefix("file://localhost")
        .or_else(|| raw.strip_prefix("file://"))
        .unwrap_or(raw);
    let path_part = stripped.split(['?', '#']).next().unwrap_or(stripped);
    let decoded = percent_decode(path_part);
    // Normalize Windows drive URIs like `/C:/foo/Main.java` -> `C:/foo/Main.java`.
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3
        && bytes.first() == Some(&b'/')
        && bytes.get(1).is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(2) == Some(&b':')
    {
        PathBuf::from(decoded.get(1..).unwrap_or(&decoded))
    } else {
        PathBuf::from(decoded)
    }
}

/// Convert a filesystem or virtual workspace [`Path`] to a valid `file://` LSP [`Uri`].
#[must_use]
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    let prefixed = if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    };
    let encoded = percent_encode_path(&prefixed);
    Uri::from_str(&format!("file://{encoded}")).ok()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        if let Some(&b) = bytes.get(i) {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn percent_encode_path(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(char::from(b));
        } else {
            out.push('%');
            let hi = usize::from(b >> 4);
            let lo = usize::from(b & 0x0F);
            out.push(char::from(HEX.get(hi).copied().unwrap_or(b'0')));
            out.push(char::from(HEX.get(lo).copied().unwrap_or(b'0')));
        }
    }
    out
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::FileId;

    #[test]
    fn test_utf16_emoji_roundtrip() {
        // ☕ is BMP (1 UTF-16 unit, 3 UTF-8 bytes); 🚀 is supplementary (2 UTF-16 units, 4 UTF-8 bytes).
        let text = "String s = \"☕🚀x\";\nint y = 1;\n";
        let sf = SourceFile::new(FileId(0), "/workspace/Main.java", text);
        let x_off = u32::try_from(text.find('x').expect("x")).expect("u32");

        let pos16 = offset_to_position(&sf, x_off, PositionEncoding::Utf16);
        // `String s = "` (12) + `☕` (1) + `🚀` (2) = 15
        assert_eq!(pos16, Position::new(0, 15));
        assert_eq!(
            position_to_offset(&sf, pos16, PositionEncoding::Utf16),
            x_off
        );

        let pos32 = offset_to_position(&sf, x_off, PositionEncoding::Utf32);
        assert_eq!(pos32, Position::new(0, 14));
        assert_eq!(
            position_to_offset(&sf, pos32, PositionEncoding::Utf32),
            x_off
        );

        let pos8 = offset_to_position(&sf, x_off, PositionEncoding::Utf8);
        assert_eq!(pos8, Position::new(0, 19));
        assert_eq!(position_to_offset(&sf, pos8, PositionEncoding::Utf8), x_off);
    }

    #[test]
    fn test_uri_path_roundtrip() {
        let uri = path_to_uri(Path::new("/workspace/my app/Main.java")).expect("uri");
        assert_eq!(uri.as_str(), "file:///workspace/my%20app/Main.java");
        assert_eq!(
            uri_to_path(&uri),
            PathBuf::from("/workspace/my app/Main.java")
        );
        assert_eq!(percent_decode("a%ZZ%ff%2f%2F"), "a%ZZ\u{fffd}//");
        assert_eq!(hex_val(b'a'), Some(10));
        assert_eq!(hex_val(b'F'), Some(15));
        assert_eq!(hex_val(b'z'), None);
    }
}
