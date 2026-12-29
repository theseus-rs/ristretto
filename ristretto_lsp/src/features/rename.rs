//! LSP `textDocument/prepareRename` and multi-file `textDocument/rename`.

use crate::document::DocumentStore;
use crate::features::ident_range_at;
use crate::position::{PositionEncoding, position_to_offset, text_range_to_lsp};
use lsp_types::{Position, PrepareRenameResponse, TextEdit, Uri, WorkspaceEdit};
use ristretto_compiler::ast::ExprKind;
use ristretto_compiler::{Analysis, FileId, Span, TextRange};
use std::collections::HashMap;

/// Validate whether the symbol at `position` in `file` can be renamed (must be a workspace source symbol).
#[must_use]
pub fn prepare_rename(
    analysis: &Analysis,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<PrepareRenameResponse> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let decl_span = analysis.definition_at(file, offset)?;
    if decl_span.file.is_synthetic() {
        return None;
    }
    let ident_range = ident_range_at(sf.text.as_str(), offset)?;
    let placeholder = ident_range.slice(sf.text.as_str())?.to_string();
    if !is_valid_java_identifier(&placeholder) {
        return None;
    }
    Some(PrepareRenameResponse::RangeWithPlaceholder {
        range: text_range_to_lsp(sf, ident_range, encoding),
        placeholder,
    })
}

/// Compute a multi-file [`WorkspaceEdit`] renaming the symbol at `position` to `new_name`.
#[must_use]
pub fn rename(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    new_name: &str,
    encoding: PositionEncoding,
) -> Option<WorkspaceEdit> {
    if !is_valid_java_identifier(new_name) {
        return None;
    }
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let decl_span = analysis.definition_at(file, offset)?;
    if decl_span.file.is_synthetic() {
        return None;
    }
    let decl_file = analysis.file(decl_span.file)?;
    let old_name = extract_decl_ident(decl_file.text.as_str(), decl_span.range)?;

    let refs = analysis.references(file, offset);
    if refs.is_empty() {
        return None;
    }

    #[expect(
        clippy::mutable_key_type,
        reason = "lsp_types::WorkspaceEdit::changes requires HashMap<Uri, Vec<TextEdit>>"
    )]
    let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
    let mut seen: ahash::AHashSet<(FileId, TextRange)> = ahash::AHashSet::new();

    for span in refs {
        if span.file.is_synthetic() {
            continue;
        }
        let Some(target_file) = analysis.file(span.file) else {
            continue;
        };
        let Some(uri) = docs.uri_for_path(target_file.path()) else {
            continue;
        };
        let Some(ident_range) = narrow_to_ident_range(analysis, target_file, span, old_name) else {
            continue;
        };
        if !seen.insert((span.file, ident_range)) {
            continue;
        }
        let range = text_range_to_lsp(target_file, ident_range, encoding);
        changes.entry(uri).or_default().push(TextEdit {
            range,
            new_text: new_name.to_string(),
        });
    }

    if changes.is_empty() {
        return None;
    }
    // Sort edits in reverse offset order per file for clean application.
    for edits in changes.values_mut() {
        edits.sort_by(|a, b| {
            b.range
                .start
                .line
                .cmp(&a.range.start.line)
                .then_with(|| b.range.start.character.cmp(&a.range.start.character))
        });
    }

    Some(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    })
}

/// Narrow a reference expression span (e.g. `obj.foo(1, 2)` or `obj.field`) down to just the
/// identifier span for `old_name`.
fn narrow_to_ident_range(
    analysis: &Analysis,
    sf: &ristretto_compiler::SourceFile,
    span: Span,
    old_name: &str,
) -> Option<TextRange> {
    let text = sf.text.as_str();
    if span.range.slice(text) == Some(old_name) {
        return Some(span.range);
    }

    // Check AST expressions matching this span to get exact `name.span` on FieldAccess / MethodCall / Ident.
    if let Some(unit) = analysis.unit(span.file) {
        for expr in &unit.arena.exprs {
            if expr.span == span {
                match &expr.kind {
                    ExprKind::Ident(id) | ExprKind::FieldAccess { name: id, .. } => {
                        if id.name.as_str() == old_name {
                            return Some(id.span.range);
                        }
                    }
                    ExprKind::MethodCall(call_id) => {
                        let call = unit.arena.method_call(*call_id);
                        if call.name.name.as_str() == old_name {
                            return Some(call.name.span.range);
                        }
                    }
                    ExprKind::MethodRef(mr) if mr.name.name.as_str() == old_name => {
                        return Some(mr.name.span.range);
                    }
                    _ => {}
                }
            }
        }
    }

    // Fallback: find the identifier token matching `old_name` inside `span.range`.
    if let Some(tokens) = analysis.tokens(span.file) {
        for tok in &tokens.tokens {
            if tok.kind == ristretto_compiler::lexer::TokenKind::Ident
                && tok.range.start >= span.range.start
                && tok.range.end <= span.range.end
                && tok.range.slice(text) == Some(old_name)
            {
                return Some(tok.range);
            }
        }
    }
    None
}

fn extract_decl_ident(text: &str, range: TextRange) -> Option<&str> {
    let slice = range.slice(text)?;
    if is_valid_java_identifier(slice) {
        return Some(slice);
    }
    // Some declaration spans cover a wider header; extract the last valid identifier inside.
    slice
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .rfind(|part| is_valid_java_identifier(part))
}

/// Validate a Java identifier (excluding reserved keywords).
#[must_use]
pub fn is_valid_java_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    if !chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
        return false;
    }
    !matches!(
        name,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "false"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "true"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "_"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_rename_guards_method_ref_fallback_and_decl_ident() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/R.java",
            "class R {\n    static void helper() {}\n    void run() {\n        Runnable r = R::helper;\n        helper();\n    }\n}\n",
        );
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/R.java"))
            .expect("fid");
        let sf = analysis.file(fid).expect("sf");
        let empty_docs = DocumentStore::new();

        // Invalid identifiers
        assert!(!is_valid_java_identifier(""));
        assert!(!is_valid_java_identifier("1abc"));
        assert!(!is_valid_java_identifier("a-b"));
        assert!(!is_valid_java_identifier("class"));
        assert!(
            rename(
                &analysis,
                &empty_docs,
                fid,
                Position::new(1, 16),
                "class",
                PositionEncoding::Utf16
            )
            .is_none()
        );

        // Invalid FileId and non-symbol position return None
        assert!(
            rename(
                &analysis,
                &empty_docs,
                FileId(999),
                Position::new(0, 0),
                "renamed",
                PositionEncoding::Utf16,
            )
            .is_none()
        );
        assert!(
            rename(
                &analysis,
                &empty_docs,
                fid,
                Position::new(0, 0),
                "renamed",
                PositionEncoding::Utf16,
            )
            .is_none()
        );

        // With registered DocumentStore, rename covers MethodRef (`R::helper`) and MethodCall (`helper()`)
        let mut docs = DocumentStore::new();
        let uri = crate::position::path_to_uri(std::path::Path::new("/R.java")).expect("uri");
        docs.register_path(std::path::Path::new("/R.java"), uri);
        let edit = rename(
            &analysis,
            &docs,
            fid,
            Position::new(1, 16),
            "renamed",
            PositionEncoding::Utf16,
        );
        assert!(edit.is_some());

        // prepare_rename on non-symbol whitespace returns None
        assert!(
            prepare_rename(&analysis, fid, Position::new(0, 0), PositionEncoding::Utf16).is_none()
        );

        // narrow_to_ident_range fallback token search (wider span covering `void helper()`)
        let wider_start =
            u32::try_from(sf.text.as_str().find("void helper").expect("decl")).expect("u32");
        let wider = Span::new(fid, TextRange::new(wider_start, wider_start + 13));
        assert!(narrow_to_ident_range(&analysis, sf, wider, "helper").is_some());
        assert!(narrow_to_ident_range(&analysis, sf, wider, "no_such_ident").is_none());

        // extract_decl_ident on wider slice
        assert_eq!(
            extract_decl_ident("int myField", TextRange::new(0, 11)),
            Some("myField")
        );
    }
}
