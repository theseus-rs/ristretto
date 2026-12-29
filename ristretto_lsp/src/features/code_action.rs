//! LSP `textDocument/codeAction`: unified compiler & generative quick-fix suggestions
//! (single-file, multi-edit, and cross-file) and `source.organizeImports`.

use crate::document::DocumentStore;
use crate::features::diagnostics::convert_diagnostic;
use crate::features::is_implicit_java_lang;
use crate::position::{PositionEncoding, lsp_range_to_text, text_range_to_lsp};
use ahash::AHashSet;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionResponse, Range, TextEdit, Uri,
    WorkspaceEdit,
};
use ristretto_compiler::{Analysis, Applicability, FileId};
use std::collections::{BTreeSet, HashMap};

/// Compute code actions (quick fixes, unified auto-imports, generative fixes, and organize imports)
/// overlapping `range`.
#[must_use]
#[expect(
    clippy::mutable_key_type,
    reason = "lsp_types::WorkspaceEdit::changes requires HashMap<Uri, Vec<TextEdit>>"
)]
pub fn code_actions(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    uri: &Uri,
    range: Range,
    only_kinds: Option<&[CodeActionKind]>,
    encoding: PositionEncoding,
) -> CodeActionResponse {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let text_range = lsp_range_to_text(sf, range, encoding);
    let mut actions: CodeActionResponse = Vec::new();

    let wants_kind = |kind: &CodeActionKind| -> bool {
        let Some(only) = only_kinds else {
            return true;
        };
        only.iter()
            .any(|k| k == kind || kind.as_str().starts_with(k.as_str()))
    };

    // 1. Unified quick fixes from `Analysis::code_actions_in_range` (covers multi-edit compiler
    //    suggestions, unified classpath/workspace auto-imports, JPMS cross-file fixes, and lazy
    //    generative IDE fixes without duplicating auto-imports or scraping diagnostic messages).
    if wants_kind(&CodeActionKind::QUICKFIX) {
        let file_diags = analysis.diagnostics(file);
        for action in analysis.code_actions_in_range(file, text_range) {
            let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
            let mut all_resolved = true;
            for edit in &action.edits {
                let Some(edit_file) = analysis.file(edit.span.file) else {
                    all_resolved = false;
                    break;
                };
                let Some(edit_uri) = docs.uri_for_path(edit_file.path()) else {
                    all_resolved = false;
                    break;
                };
                changes.entry(edit_uri).or_default().push(TextEdit {
                    range: text_range_to_lsp(edit_file, edit.span.range, encoding),
                    new_text: edit.new_text.clone(),
                });
            }
            if !all_resolved || changes.is_empty() {
                continue;
            }
            let linked_diags: Vec<lsp_types::Diagnostic> = file_diags
                .iter()
                .filter(|d| d.code == action.diagnostic_code && d.span == action.diagnostic_span)
                .map(|d| convert_diagnostic(analysis, docs, sf, d, encoding))
                .collect();
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: action.title,
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: (!linked_diags.is_empty()).then_some(linked_diags),
                is_preferred: Some(action.applicability == Applicability::MachineApplicable),
                edit: Some(WorkspaceEdit {
                    changes: Some(changes),
                    ..WorkspaceEdit::default()
                }),
                ..CodeAction::default()
            }));
        }
    }

    // 2. Source action: Organize Imports.
    if wants_kind(&CodeActionKind::SOURCE_ORGANIZE_IMPORTS)
        && let Some(action) = organize_imports_action(analysis, sf, file, uri, encoding)
    {
        actions.push(CodeActionOrCommand::CodeAction(action));
    }

    actions
}

#[expect(
    clippy::mutable_key_type,
    reason = "lsp_types::WorkspaceEdit::changes requires HashMap<Uri, Vec<TextEdit>>"
)]
fn organize_imports_action(
    analysis: &Analysis,
    sf: &ristretto_compiler::SourceFile,
    file: FileId,
    uri: &Uri,
    encoding: PositionEncoding,
) -> Option<CodeAction> {
    let unit = analysis.unit(file)?;
    if unit.imports.is_empty() {
        return None;
    }
    let tokens = analysis.tokens(file)?;
    let text = sf.text.as_str();
    let first_start = unit.imports.first()?.span.range.start;
    let last_end = unit.imports.last()?.span.range.end;

    // Collect all identifiers used outside the import section to drop unused single-type imports.
    let mut used_idents: AHashSet<&str> = AHashSet::new();
    for (idx, tok) in tokens.tokens.iter().enumerate() {
        if tok.kind == ristretto_compiler::lexer::TokenKind::Ident
            && (tok.range.start < first_start || tok.range.start >= last_end)
        {
            used_idents.insert(tokens.text_at(idx, text));
        }
    }

    let mut static_imports = BTreeSet::new();
    let mut regular_imports = BTreeSet::new();
    let mut module_imports = BTreeSet::new();

    for imp in &unit.imports {
        let dotted = imp.name.to_dotted();
        match imp.kind {
            ristretto_compiler::ast::ImportKind::SingleType => {
                let simple = dotted.rsplit('.').next().unwrap_or("");
                if used_idents.contains(simple) && !is_implicit_java_lang(&dotted) {
                    regular_imports.insert(format!("import {dotted};"));
                }
            }
            ristretto_compiler::ast::ImportKind::TypeOnDemand => {
                regular_imports.insert(format!("import {dotted}.*;"));
            }
            ristretto_compiler::ast::ImportKind::SingleStatic => {
                let simple = dotted.rsplit('.').next().unwrap_or("");
                if used_idents.contains(simple) {
                    static_imports.insert(format!("import static {dotted};"));
                }
            }
            ristretto_compiler::ast::ImportKind::StaticOnDemand => {
                static_imports.insert(format!("import static {dotted}.*;"));
            }
            ristretto_compiler::ast::ImportKind::Module => {
                module_imports.insert(format!("import module {dotted};"));
            }
        }
    }

    let mut groups: Vec<String> = Vec::new();
    if !module_imports.is_empty() {
        groups.push(module_imports.into_iter().collect::<Vec<_>>().join("\n"));
    }
    if !static_imports.is_empty() {
        groups.push(static_imports.into_iter().collect::<Vec<_>>().join("\n"));
    }
    if !regular_imports.is_empty() {
        groups.push(regular_imports.into_iter().collect::<Vec<_>>().join("\n"));
    }
    let replacement = groups.join("\n\n");
    let original = text
        .get(first_start as usize..last_end as usize)
        .unwrap_or("");
    if replacement == original {
        return None;
    }

    let mut changes = HashMap::new();
    changes.insert(
        uri.clone(),
        vec![TextEdit {
            range: text_range_to_lsp(
                sf,
                ristretto_compiler::TextRange::new(first_start, last_end),
                encoding,
            ),
            new_text: replacement,
        }],
    );
    Some(CodeAction {
        title: "Organize imports".to_string(),
        kind: Some(CodeActionKind::SOURCE_ORGANIZE_IMPORTS),
        edit: Some(WorkspaceEdit {
            changes: Some(changes),
            ..WorkspaceEdit::default()
        }),
        ..CodeAction::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::str::FromStr;
    use std::sync::Arc;

    #[test]
    fn covers_code_actions_unregistered_doc_and_missing_file() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file("/pkg/Helper.java", "package pkg;\npublic class Helper {}\n");
        ws.set_file("/Main.java", "class Main { Helper h; }\n");
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/Main.java"))
            .expect("fid");
        let uri = Uri::from_str("file:///Main.java").expect("uri");
        let full_range = Range::new(Position::new(0, 0), Position::new(1, 0));

        // Missing file returns empty
        assert_eq!(
            code_actions(
                &analysis,
                &DocumentStore::new(),
                FileId(999),
                &uri,
                full_range,
                None,
                PositionEncoding::Utf16
            ),
            Vec::new()
        );

        // Unregistered DocumentStore causes `docs.uri_for_path` to return None and skip quickfix edits
        let empty_docs = DocumentStore::new();
        let _ = code_actions(
            &analysis,
            &empty_docs,
            fid,
            &uri,
            full_range,
            None,
            PositionEncoding::Utf16,
        );

        // Filtered by non-matching kind
        let only_refactor = [CodeActionKind::REFACTOR];
        assert_eq!(
            code_actions(
                &analysis,
                &empty_docs,
                fid,
                &uri,
                full_range,
                Some(&only_refactor),
                PositionEncoding::Utf16
            ),
            Vec::new()
        );
    }
}
