//! Shared formatting, Javadoc extraction, and span-to-location utilities for LSP features.

use crate::document::DocumentStore;
use crate::position::{PositionEncoding, text_range_to_lsp};
use lsp_types::Location;
use ristretto_compiler::{Analysis, Span};

/// Convert a compiler [`Span`] into an LSP [`Location`] using `analysis` and `docs`.
#[must_use]
pub fn span_to_location(
    analysis: &Analysis,
    docs: &DocumentStore,
    span: Span,
    encoding: PositionEncoding,
) -> Option<Location> {
    if span.file.is_synthetic() {
        return None;
    }
    let file = analysis.file(span.file)?;
    let uri = docs.uri_for_path(file.path())?;
    let range = text_range_to_lsp(file, span.range, encoding);
    Some(Location { uri, range })
}

/// Format a JVM internal type name (`java/lang/String`) into dotted Java display form (`java.lang.String`).
#[must_use]
pub fn format_internal_name(internal: &str) -> String {
    internal.replace(['/', '$'], ".")
}

/// Return `true` if `fqn` is a direct member of `java.lang` (implicitly imported in Java),
/// excluding subpackages such as `java.lang.reflect` or `java.lang.annotation`.
#[must_use]
pub fn is_implicit_java_lang(fqn: &str) -> bool {
    fqn.strip_prefix("java.lang.")
        .is_some_and(|rest| !rest.contains('.'))
}

/// Format a short type name for readable hover/inlay hints (`java.lang.String` -> `String`).
#[must_use]
pub fn short_type_display(full: &str) -> String {
    if is_implicit_java_lang(full)
        && let Some(rest) = full.strip_prefix("java.lang.")
    {
        return rest.to_string();
    }
    full.to_string()
}

/// Return the UTF-8 byte [`TextRange`](ristretto_compiler::TextRange) of the Java identifier
/// covering `offset` in `text`, supporting Unicode Java identifiers.
#[must_use]
pub fn ident_range_at(
    text: &str,
    offset: ristretto_compiler::TextSize,
) -> Option<ristretto_compiler::TextRange> {
    let mut idx = (offset as usize).min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let before = text.get(..idx).unwrap_or("");
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident(c))
        .last()
        .map_or(idx, |(i, _)| i);
    let after = text.get(idx..).unwrap_or("");
    let end_rel = after
        .char_indices()
        .take_while(|&(_, c)| is_ident(c))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    let end = idx + end_rel;
    (start < end).then(|| ristretto_compiler::TextRange::from_usize(start, end))
}

/// Extract a cleaned Markdown Javadoc comment immediately preceding byte offset `decl_start` in `file`.
#[must_use]
pub fn extract_javadoc(
    analysis: &Analysis,
    file: ristretto_compiler::FileId,
    decl_start: u32,
) -> Option<String> {
    let sf = analysis.file(file)?;
    let tokens = analysis.tokens(file)?;
    let text = sf.text.as_str();

    // Find the last DocComment trivia whose end <= decl_start with only whitespace/newlines/annotations between them.
    let mut candidate: Option<&str> = None;
    for triv in &tokens.trivia {
        if triv.range.end > decl_start {
            break;
        }
        if triv.kind == ristretto_compiler::lexer::TriviaKind::DocComment {
            let between = text
                .get(triv.range.end as usize..decl_start as usize)
                .unwrap_or("");
            let only_ws_or_annotations = between.lines().all(|line| {
                let t = line.trim();
                t.is_empty() || t.starts_with('@')
            });
            if only_ws_or_annotations {
                candidate = text.get(triv.range.start as usize..triv.range.end as usize);
            }
        }
    }
    candidate.map(clean_javadoc)
}

fn clean_javadoc(raw: &str) -> String {
    let inner = raw
        .strip_prefix("/**")
        .unwrap_or(raw)
        .strip_suffix("*/")
        .unwrap_or(raw);
    let mut lines = Vec::new();
    for line in inner.lines() {
        let trimmed = line.trim();
        let stripped = trimmed
            .strip_prefix("* ")
            .or_else(|| trimmed.strip_prefix('*'))
            .unwrap_or(trimmed);
        lines.push(stripped.trim_end());
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn extract_javadoc_stops_at_comments_after_decl_start() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file("/A.java", "class A {}\n/** later */\nclass B {}\n");
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/A.java"))
            .expect("fid");
        assert!(extract_javadoc(&analysis, fid, 0).is_none());
    }
}
