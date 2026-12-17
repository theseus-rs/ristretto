//! LSP `textDocument/codeAction`: compiler quick-fix suggestions, auto-import missing classes,
//! and `source.organizeImports`.

use crate::document::DocumentStore;
use crate::features::completion::import_insertion_line;
use crate::features::{format_internal_name, is_implicit_java_lang};
use crate::position::{PositionEncoding, lsp_range_to_text, text_range_to_lsp};
use ahash::AHashSet;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionResponse, Position, Range, TextEdit,
    Uri, WorkspaceEdit,
};
use ristretto_compiler::{Analysis, Applicability, FileId};
use std::collections::{BTreeSet, HashMap};

/// Compute code actions (quick fixes, auto-imports, and organize imports) overlapping `range`.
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

    // 1. Quick fixes from compiler diagnostic suggestions overlapping `range`.
    if wants_kind(&CodeActionKind::QUICKFIX) {
        let mut seen_titles = AHashSet::new();
        for diag in analysis.diagnostics(file) {
            if !ranges_overlap(diag.span.range, text_range) {
                continue;
            }
            for sugg in &diag.suggestions {
                if sugg.span.file.is_synthetic() {
                    continue;
                }
                let Some(edit_file) = analysis.file(sugg.span.file) else {
                    continue;
                };
                let Some(edit_uri) = docs.uri_for_path(edit_file.path()) else {
                    continue;
                };
                if !seen_titles.insert((sugg.message.clone(), sugg.replacement.clone())) {
                    continue;
                }
                let mut changes = HashMap::new();
                changes.insert(
                    edit_uri,
                    vec![TextEdit {
                        range: text_range_to_lsp(edit_file, sugg.span.range, encoding),
                        new_text: sugg.replacement.clone(),
                    }],
                );
                actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                    title: sugg.message.clone(),
                    kind: Some(CodeActionKind::QUICKFIX),
                    is_preferred: Some(sugg.applicability == Applicability::MachineApplicable),
                    edit: Some(WorkspaceEdit {
                        changes: Some(changes),
                        ..WorkspaceEdit::default()
                    }),
                    ..CodeAction::default()
                }));
            }

            // 2. Auto-import quick fix for unresolved type names (`cannot find symbol` / unknown type).
            if let Some(symbol_name) = extract_unresolved_type_name(sf.text.as_str(), diag) {
                add_auto_import_actions(
                    analysis,
                    sf,
                    file,
                    uri,
                    &symbol_name,
                    &mut seen_titles,
                    &mut actions,
                );
            }
        }
    }

    // 3. Source action: Organize Imports.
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
fn add_auto_import_actions(
    analysis: &Analysis,
    sf: &ristretto_compiler::SourceFile,
    file: FileId,
    uri: &Uri,
    symbol_name: &str,
    seen: &mut AHashSet<(String, String)>,
    actions: &mut CodeActionResponse,
) {
    let Some(unit) = analysis.unit(file) else {
        return;
    };
    let insert_line = import_insertion_line(sf, unit);
    let existing: AHashSet<String> = unit.imports.iter().map(|i| i.name.to_dotted()).collect();
    let current_pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_dotted());

    let mut candidates = BTreeSet::new();
    let symbols = analysis.symbols().for_file(file);
    for cls in symbols.source_classes_iter() {
        if cls.simple_name.as_str() == symbol_name && !cls.package.is_empty() {
            let fqn = format_internal_name(&cls.internal_name);
            if cls.package.replace('/', ".") != current_pkg {
                candidates.insert(fqn);
            }
        }
    }
    for internal in symbols
        .classpath
        .search_classes_by_simple_name(symbol_name, true, 8)
    {
        let fqn = format_internal_name(&internal);
        if !is_implicit_java_lang(&fqn) && fqn.contains('.') {
            candidates.insert(fqn);
        }
    }

    for fqn in candidates {
        if existing.contains(&fqn) {
            continue;
        }
        let title = format!("Import '{fqn}'");
        if !seen.insert((title.clone(), fqn.clone())) {
            continue;
        }
        let mut changes = HashMap::new();
        changes.insert(
            uri.clone(),
            vec![TextEdit {
                range: Range::new(Position::new(insert_line, 0), Position::new(insert_line, 0)),
                new_text: format!("import {fqn};\n"),
            }],
        );
        actions.push(CodeActionOrCommand::CodeAction(CodeAction {
            title,
            kind: Some(CodeActionKind::QUICKFIX),
            is_preferred: Some(fqn.starts_with("java.util.")),
            edit: Some(WorkspaceEdit {
                changes: Some(changes),
                ..WorkspaceEdit::default()
            }),
            ..CodeAction::default()
        }));
    }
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

fn extract_unresolved_type_name(
    text: &str,
    diag: &ristretto_compiler::Diagnostic,
) -> Option<String> {
    let msg_lower = diag.message.to_ascii_lowercase();
    if !(msg_lower.contains("cannot find symbol")
        || msg_lower.contains("unknown type")
        || msg_lower.contains("cannot resolve")
        || msg_lower.contains("not found"))
    {
        return None;
    }
    let slice = diag.span.range.slice(text)?.trim();
    let ident = slice.rsplit('.').next().unwrap_or(slice);
    // Java class names start with an uppercase ASCII letter.
    let first = ident.chars().next()?;
    (first.is_ascii_uppercase()
        && ident
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$'))
    .then(|| ident.to_string())
}

const fn ranges_overlap(
    a: ristretto_compiler::TextRange,
    b: ristretto_compiler::TextRange,
) -> bool {
    a.start <= b.end && b.start <= a.end
}
