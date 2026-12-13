//! Source file identifiers, byte spans, and line/column indexing.

use std::fmt::{self, Display, Formatter};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Opaque identifier for a source file in a compilation session or workspace.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileId(pub u32);

impl FileId {
    /// Sentinel file identifier used for synthetic or generated nodes without a source file.
    pub const SYNTHETIC: Self = Self(u32::MAX);

    /// Return `true` if this identifier refers to a synthetic node rather than a real file.
    #[must_use]
    pub const fn is_synthetic(self) -> bool {
        self.0 == u32::MAX
    }

    /// Return the zero-based numeric index of this file identifier.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Byte offset within a source file.
pub type TextSize = u32;

/// Half-open byte range `[start, end)` within a source file.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TextRange {
    /// Inclusive start byte offset.
    pub start: TextSize,
    /// Exclusive end byte offset.
    pub end: TextSize,
}

impl TextRange {
    /// Empty range at byte offset `0`.
    pub const EMPTY: Self = Self { start: 0, end: 0 };

    /// Create a range `[start, end)`, clamping `end` to be at least `start`.
    #[must_use]
    pub const fn new(start: TextSize, end: TextSize) -> Self {
        let clamped_end = if end < start { start } else { end };
        Self {
            start,
            end: clamped_end,
        }
    }

    /// Create a zero-length range at `offset`.
    #[must_use]
    pub const fn empty(offset: TextSize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    /// Create a range from `usize` offsets, saturating at `u32::MAX`.
    #[must_use]
    pub fn from_usize(start: usize, end: usize) -> Self {
        let s = u32::try_from(start).unwrap_or(u32::MAX);
        let e = u32::try_from(end).unwrap_or(u32::MAX);
        Self::new(s, e)
    }

    /// Return the length in bytes.
    #[must_use]
    pub const fn len(self) -> TextSize {
        self.end.saturating_sub(self.start)
    }

    /// Return `true` if the range has zero length.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Return the smallest range covering both `self` and `other`.
    #[must_use]
    pub const fn cover(self, other: Self) -> Self {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }

    /// Return `true` if `offset` lies within `[start, end)` (or equals `start` when empty).
    #[must_use]
    pub const fn contains(self, offset: TextSize) -> bool {
        if self.start == self.end {
            offset == self.start
        } else {
            offset >= self.start && offset < self.end
        }
    }

    /// Return `true` if `offset` lies within `[start, end]` inclusive of both endpoints.
    #[must_use]
    pub const fn contains_inclusive(self, offset: TextSize) -> bool {
        offset >= self.start && offset <= self.end
    }

    /// Slice `text` using this byte range if the bounds fall on valid UTF-8 boundaries.
    #[must_use]
    pub fn slice(self, text: &str) -> Option<&str> {
        text.get(self.start as usize..self.end as usize)
    }
}

/// Source span combining a [`FileId`] and a [`TextRange`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Span {
    /// File containing this span.
    pub file: FileId,
    /// Byte range within `file`.
    pub range: TextRange,
}

impl Span {
    /// Synthetic empty span.
    pub const SYNTHETIC: Self = Self {
        file: FileId::SYNTHETIC,
        range: TextRange::EMPTY,
    };

    /// Create a new span for `file` and `range`.
    #[must_use]
    pub const fn new(file: FileId, range: TextRange) -> Self {
        Self { file, range }
    }

    /// Create a new span from start/end byte offsets.
    #[must_use]
    pub const fn offsets(file: FileId, start: TextSize, end: TextSize) -> Self {
        Self {
            file,
            range: TextRange::new(start, end),
        }
    }

    /// Merge two spans in the same file, keeping `self.file`.
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        if self.file.0 == other.file.0 {
            Self {
                file: self.file,
                range: self.range.cover(other.range),
            }
        } else {
            self
        }
    }
}

/// 1-based line and column position within a source file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LineCol {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number (UTF-8 character count; tabs count as 1 column).
    pub column: u32,
}

impl LineCol {
    /// Create a 1-based line and column coordinate.
    #[must_use]
    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

/// Fast `O(log N)` byte-offset to line/column lookup table for a single source file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineIndex {
    /// Byte offset of the start of each line (`line_starts[0] == 0`).
    line_starts: Vec<TextSize>,
    /// Total byte length of the source text.
    len: TextSize,
}

impl LineIndex {
    /// Build a line index for `text` using SIMD-accelerated newline scanning (`memchr`).
    #[must_use]
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut line_starts = Vec::with_capacity(bytes.len() / 32 + 1);
        line_starts.push(0);
        let mut offset = 0usize;
        while offset < bytes.len() {
            let Some(slice) = bytes.get(offset..) else {
                break;
            };
            if let Some(rel) = memchr::memchr(b'\n', slice) {
                let next = offset + rel + 1;
                if let Ok(pos) = u32::try_from(next) {
                    line_starts.push(pos);
                }
                offset = next;
            } else {
                break;
            }
        }
        // Also track standalone `\r` line breaks (JLS §3.4 allows CR without LF).
        if let Some(first_cr) = memchr::memchr(b'\r', bytes) {
            let mut cr_starts = Vec::new();
            let mut idx = first_cr;
            loop {
                if bytes.get(idx + 1) != Some(&b'\n')
                    && let Ok(pos) = u32::try_from(idx + 1)
                {
                    cr_starts.push(pos);
                }
                let next_start = idx + 1;
                let Some(slice) = bytes.get(next_start..) else {
                    break;
                };
                let Some(rel) = memchr::memchr(b'\r', slice) else {
                    break;
                };
                idx = next_start + rel;
            }
            if !cr_starts.is_empty() {
                line_starts.extend(cr_starts);
                line_starts.sort_unstable();
                line_starts.dedup();
            }
        }
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        Self { line_starts, len }
    }

    /// Return the total number of lines in the file (at least 1).
    #[must_use]
    pub fn line_count(&self) -> u32 {
        u32::try_from(self.line_starts.len()).unwrap_or(u32::MAX)
    }

    /// Convert a byte offset into a 1-based [`LineCol`].
    #[must_use]
    pub fn line_col(&self, text: &str, offset: TextSize) -> LineCol {
        let clamped = offset.min(self.len);
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(exact) => exact,
            Err(insert) => insert.saturating_sub(1),
        };
        let line_start = self.line_starts.get(line_idx).copied().unwrap_or(0) as usize;
        let target = clamped as usize;
        let col = text.get(line_start..target).map_or_else(
            || {
                // Fallback when offset falls inside a multi-byte UTF-8 sequence.
                let mut end = target.min(text.len());
                while end > line_start && !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.get(line_start..end).map_or(0, |s| s.chars().count())
            },
            |s| s.chars().count(),
        );
        LineCol {
            line: u32::try_from(line_idx + 1).unwrap_or(u32::MAX),
            column: u32::try_from(col + 1).unwrap_or(u32::MAX),
        }
    }

    /// Return the 1-based line number for a byte offset without counting columns.
    #[must_use]
    pub fn line_number(&self, offset: TextSize) -> u32 {
        let clamped = offset.min(self.len);
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(exact) => exact,
            Err(insert) => insert.saturating_sub(1),
        };
        u32::try_from(line_idx + 1).unwrap_or(u32::MAX)
    }

    /// Return the text of a 1-based line (without trailing `\r` or `\n`).
    #[must_use]
    pub fn line_text<'a>(&self, text: &'a str, line: u32) -> &'a str {
        let idx = line.saturating_sub(1) as usize;
        let Some(&start) = self.line_starts.get(idx) else {
            return "";
        };
        let end = self.line_starts.get(idx + 1).copied().unwrap_or(self.len);
        let slice = text.get(start as usize..end as usize).unwrap_or("");
        slice.trim_end_matches(['\r', '\n'])
    }

    /// Return the byte range of a 1-based line (excluding trailing line endings).
    #[must_use]
    pub fn line_range(&self, text: &str, line: u32) -> Option<TextRange> {
        let idx = line.saturating_sub(1) as usize;
        let start = *self.line_starts.get(idx)?;
        let line_str = self.line_text(text, line);
        let end = start.saturating_add(u32::try_from(line_str.len()).unwrap_or(0));
        Some(TextRange::new(start, end))
    }

    /// Convert a 1-based `(line, column)` back to a byte offset.
    #[must_use]
    pub fn offset(&self, text: &str, pos: LineCol) -> TextSize {
        let idx = pos.line.saturating_sub(1) as usize;
        let Some(&start) = self.line_starts.get(idx) else {
            return self.len;
        };
        let line_str = self.line_text(text, pos.line);
        let target_col = pos.column.saturating_sub(1) as usize;
        let rel = line_str
            .char_indices()
            .nth(target_col)
            .map_or(line_str.len(), |(byte_idx, _)| byte_idx);
        start.saturating_add(u32::try_from(rel).unwrap_or(0))
    }
}

/// Zero-copy shared UTF-8 source text backing a [`SourceFile`].
///
/// Accepts either an owned `String` (moved without copying bytes) or a pre-shared `Arc<str>`.
#[derive(Clone, Debug)]
pub enum SourceText {
    /// Owned `String` shared via `Arc` without reallocating or copying bytes.
    Owned(Arc<String>),
    /// Shared `Arc<str>` slice (e.g., from [`crate::SourceUnit`] or [`crate::Workspace`]).
    Shared(Arc<str>),
}

impl SourceText {
    /// Borrow the underlying UTF-8 string slice.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Owned(s) => s.as_str(),
            Self::Shared(s) => s.as_ref(),
        }
    }
}

impl Deref for SourceText {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for SourceText {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Display for SourceText {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for SourceText {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SourceText {}

impl From<String> for SourceText {
    #[inline]
    fn from(value: String) -> Self {
        Self::Owned(Arc::new(value))
    }
}

impl From<Arc<str>> for SourceText {
    #[inline]
    fn from(value: Arc<str>) -> Self {
        Self::Shared(value)
    }
}

impl From<&str> for SourceText {
    #[inline]
    fn from(value: &str) -> Self {
        Self::Shared(Arc::from(value))
    }
}

/// An immutable source file loaded into the compiler or workspace.
#[derive(Clone, Debug)]
pub struct SourceFile {
    /// Unique identifier within the session/workspace.
    pub id: FileId,
    /// Display path or virtual path (e.g., `src/Main.java` or `Main.java`).
    pub path: PathBuf,
    /// Source contents (UTF-8, zero-copy for both `String` and `Arc<str>`).
    pub text: SourceText,
    /// Archive entry paths are virtual and cannot receive adjacent class files.
    pub(crate) from_archive: bool,
    /// Lazily computed line index for fast diagnostic/LSP/`LineNumberTable` queries.
    line_index: Arc<OnceLock<LineIndex>>,
}

impl SourceFile {
    /// Create a new [`SourceFile`] with lazy [`LineIndex`] initialization.
    #[must_use]
    pub fn new(id: FileId, path: impl Into<PathBuf>, text: impl Into<SourceText>) -> Self {
        Self {
            id,
            path: path.into(),
            text: text.into(),
            from_archive: false,
            line_index: Arc::new(OnceLock::new()),
        }
    }

    /// Borrow (lazily initializing on first access) the [`LineIndex`] for this file.
    #[inline]
    #[must_use]
    pub fn line_index(&self) -> &LineIndex {
        self.line_index.get_or_init(|| LineIndex::new(&self.text))
    }

    /// Return the file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return the base file name suitable for the JVM `SourceFile` class attribute.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Unknown.java")
    }

    /// Convert a byte offset in this file to a 1-based [`LineCol`].
    #[must_use]
    pub fn line_col(&self, offset: TextSize) -> LineCol {
        self.line_index().line_col(&self.text, offset)
    }

    /// Return the text of a 1-based line.
    #[must_use]
    pub fn line_text(&self, line: u32) -> &str {
        self.line_index().line_text(&self.text, line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_line_index_lf_and_crlf() {
        let text = "class A {\r\n    int x = 1;\n}\n";
        let index = LineIndex::new(text);
        assert_eq!(index.line_col(text, 0), LineCol::new(1, 1));
        assert_eq!(index.line_col(text, 6), LineCol::new(1, 7));
        assert_eq!(index.line_col(text, 11), LineCol::new(2, 1));
        assert_eq!(index.line_col(text, 15), LineCol::new(2, 5));
        assert_eq!(index.line_text(text, 1), "class A {");
        assert_eq!(index.line_text(text, 2), "    int x = 1;");
        assert_eq!(index.line_text(text, 3), "}");
        assert_eq!(index.offset(text, LineCol::new(2, 5)), 15);
    }

    #[test]
    fn test_text_range_cover_and_contains() {
        let a = TextRange::new(2, 5);
        let b = TextRange::new(4, 10);
        assert_eq!(a.cover(b), TextRange::new(2, 10));
        assert!(a.contains(2));
        assert!(a.contains(4));
        assert!(!a.contains(5));
        assert!(a.contains_inclusive(5));
    }
}
