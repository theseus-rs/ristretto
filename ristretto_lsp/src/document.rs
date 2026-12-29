//! Open document tracking and incremental LSP text synchronization.

use crate::position::{PositionEncoding, position_to_offset_raw, uri_to_path};
use ahash::AHashMap;
use lsp_types::{TextDocumentContentChangeEvent, Uri};
use ristretto_compiler::LineIndex;
use std::path::{Path, PathBuf};

/// State of a single open document tracked by the LSP client.
#[derive(Clone, Debug)]
pub struct OpenDocument {
    /// Original client URI.
    pub uri: Uri,
    /// Normalized workspace path key.
    pub path: PathBuf,
    /// Latest LSP document version.
    pub version: i32,
    /// Current UTF-8 source text.
    pub text: String,
}

/// Tracks open documents and maintains bidirectional `Uri <-> normalized PathBuf` mappings.
#[derive(Debug, Default)]
pub struct DocumentStore {
    open: AHashMap<Uri, OpenDocument>,
    path_to_uri: AHashMap<PathBuf, Uri>,
}

impl DocumentStore {
    /// Create an empty document store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a newly opened document and return its workspace path.
    pub fn open(&mut self, uri: Uri, version: i32, text: String) -> PathBuf {
        let path = normalize_path(&uri_to_path(&uri));
        self.path_to_uri.insert(path.clone(), uri.clone());
        self.open.insert(
            uri.clone(),
            OpenDocument {
                uri,
                path: path.clone(),
                version,
                text,
            },
        );
        path
    }

    /// Register a non-open workspace file path so cross-file navigation can produce its [`Uri`].
    pub fn register_path(&mut self, path: &Path, uri: Uri) {
        let norm = normalize_path(path);
        self.path_to_uri.entry(norm).or_insert(uri);
    }

    /// Apply a sequence of LSP full or incremental edits to an open document.
    ///
    /// Returns `(path, updated_text)` if the document is open.
    pub fn apply_changes(
        &mut self,
        uri: &Uri,
        version: i32,
        changes: &[TextDocumentContentChangeEvent],
        encoding: PositionEncoding,
    ) -> Option<(PathBuf, String)> {
        let doc = self.open.get_mut(uri)?;
        doc.version = version;
        for change in changes {
            if let Some(range) = change.range {
                let line_index = LineIndex::new(&doc.text);
                let start =
                    position_to_offset_raw(&doc.text, &line_index, range.start, encoding) as usize;
                let end =
                    position_to_offset_raw(&doc.text, &line_index, range.end, encoding) as usize;
                let clamped_start = start.min(doc.text.len());
                let clamped_end = end.clamp(clamped_start, doc.text.len());
                if doc.text.is_char_boundary(clamped_start)
                    && doc.text.is_char_boundary(clamped_end)
                {
                    doc.text
                        .replace_range(clamped_start..clamped_end, &change.text);
                }
            } else {
                doc.text.clone_from(&change.text);
            }
        }
        Some((doc.path.clone(), doc.text.clone()))
    }

    /// Remove a document from the open set and return its workspace path if it was open.
    pub fn close(&mut self, uri: &Uri) -> Option<PathBuf> {
        self.open.remove(uri).map(|doc| doc.path)
    }

    /// Look up an open document by [`Uri`].
    #[must_use]
    pub fn get(&self, uri: &Uri) -> Option<&OpenDocument> {
        self.open.get(uri)
    }

    /// Look up the workspace path for a [`Uri`], even if not currently open.
    #[must_use]
    pub fn path_for_uri(&self, uri: &Uri) -> PathBuf {
        self.open
            .get(uri)
            .map_or_else(|| normalize_path(&uri_to_path(uri)), |d| d.path.clone())
    }

    /// Look up the [`Uri`] associated with a normalized workspace path.
    #[must_use]
    pub fn uri_for_path(&self, path: &Path) -> Option<Uri> {
        let norm = normalize_path(path);
        self.path_to_uri
            .get(&norm)
            .cloned()
            .or_else(|| crate::position::path_to_uri(path))
    }

    /// Return `true` if `uri` is currently open in the editor.
    #[must_use]
    pub fn is_open(&self, uri: &Uri) -> bool {
        self.open.contains_key(uri)
    }

    /// Iterate over all currently open documents.
    pub fn open_documents(&self) -> impl Iterator<Item = &OpenDocument> {
        self.open.values()
    }
}

/// Normalize path separators consistently with `ristretto_compiler::Workspace`.
#[must_use]
pub fn normalize_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy().replace('\\', "/");
    let leading_slash = raw.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    let joined = parts.join("/");
    if leading_slash {
        PathBuf::from(format!("/{joined}"))
    } else {
        PathBuf::from(joined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};
    use std::str::FromStr;

    #[test]
    fn test_incremental_edits() {
        let mut store = DocumentStore::new();
        let uri = Uri::from_str("file:///workspace/Main.java").expect("uri");
        store.open(
            uri.clone(),
            1,
            "class Main {\n    int x = 1;\n}\n".to_string(),
        );
        let (_, text) = store
            .apply_changes(
                &uri,
                2,
                &[TextDocumentContentChangeEvent {
                    range: Some(Range::new(Position::new(1, 12), Position::new(1, 13))),
                    range_length: None,
                    text: "42".to_string(),
                }],
                PositionEncoding::Utf16,
            )
            .expect("updated");
        assert_eq!(text, "class Main {\n    int x = 42;\n}\n");
        let (_, replaced) = store
            .apply_changes(
                &uri,
                3,
                &[TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "class Replaced {}\n".to_string(),
                }],
                PositionEncoding::Utf16,
            )
            .expect("replaced");
        assert_eq!(replaced, "class Replaced {}\n");
    }
}
