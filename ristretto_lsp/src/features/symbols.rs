//! LSP `textDocument/documentSymbol` and `workspace/symbol`.

use crate::document::DocumentStore;
use crate::features::{format_internal_name, span_to_location};
use crate::position::{PositionEncoding, text_range_to_lsp};
use lsp_types::{
    DocumentSymbol, DocumentSymbolResponse, Location, SymbolInformation, SymbolKind,
    WorkspaceSymbolResponse,
};
use ristretto_compiler::{
    Analysis, DocumentSymbol as CompilerDocSymbol, FileId, SymbolKind as CompilerSymbolKind,
};

/// Return hierarchical [`DocumentSymbol`] outline for `file`.
#[must_use]
pub fn document_symbols(
    analysis: &Analysis,
    file: FileId,
    encoding: PositionEncoding,
) -> DocumentSymbolResponse {
    let Some(sf) = analysis.file(file) else {
        return DocumentSymbolResponse::Nested(Vec::new());
    };
    let raw = analysis.document_symbols(file);
    let symbols = raw
        .iter()
        .map(|s| convert_doc_symbol(sf, s, encoding))
        .collect();
    DocumentSymbolResponse::Nested(symbols)
}

#[expect(
    deprecated,
    reason = "lsp-types DocumentSymbol requires initializing deprecated: None field"
)]
fn convert_doc_symbol(
    sf: &ristretto_compiler::SourceFile,
    sym: &CompilerDocSymbol,
    encoding: PositionEncoding,
) -> DocumentSymbol {
    let kind = convert_symbol_kind(sym.kind);
    let range = text_range_to_lsp(sf, sym.range, encoding);
    let selection_range = text_range_to_lsp(sf, sym.selection_range, encoding);
    let children: Vec<DocumentSymbol> = sym
        .children
        .iter()
        .map(|c| convert_doc_symbol(sf, c, encoding))
        .collect();
    DocumentSymbol {
        name: sym.name.clone(),
        detail: None,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range,
        children: Some(children),
    }
}

const fn convert_symbol_kind(kind: CompilerSymbolKind) -> SymbolKind {
    match kind {
        CompilerSymbolKind::Class => SymbolKind::CLASS,
        CompilerSymbolKind::Interface => SymbolKind::INTERFACE,
        CompilerSymbolKind::Enum => SymbolKind::ENUM,
        CompilerSymbolKind::Field => SymbolKind::FIELD,
        CompilerSymbolKind::Method => SymbolKind::METHOD,
        CompilerSymbolKind::Constructor => SymbolKind::CONSTRUCTOR,
    }
}

/// Search workspace source types, fields, and methods matching `query` (case-insensitive substring).
#[must_use]
#[expect(
    deprecated,
    reason = "lsp-types SymbolInformation requires initializing deprecated: None field"
)]
pub fn workspace_symbols(
    analysis: &Analysis,
    docs: &DocumentStore,
    query: &str,
    encoding: PositionEncoding,
) -> WorkspaceSymbolResponse {
    let query_lower = query.to_ascii_lowercase();
    let mut results: Vec<SymbolInformation> = Vec::new();

    for cls in analysis.symbols().source_classes_iter() {
        if cls.simple_name.is_empty() || cls.name_span.file.is_synthetic() {
            continue;
        }
        let container = if cls.package.is_empty() {
            None
        } else {
            Some(cls.package.replace('/', "."))
        };
        let cls_name = cls.simple_name.as_str();
        if !cls.is_compact_source
            && matches_query(cls_name, &query_lower)
            && let Some(location) = span_to_location(analysis, docs, cls.name_span, encoding)
        {
            let kind = match cls.kind {
                ristretto_compiler::sema::ClassKind::Class
                | ristretto_compiler::sema::ClassKind::Record => SymbolKind::CLASS,
                ristretto_compiler::sema::ClassKind::Interface
                | ristretto_compiler::sema::ClassKind::Annotation => SymbolKind::INTERFACE,
                ristretto_compiler::sema::ClassKind::Enum => SymbolKind::ENUM,
            };
            results.push(SymbolInformation {
                name: cls_name.to_string(),
                kind,
                tags: None,
                deprecated: None,
                location,
                container_name: container,
            });
        }

        let owner_container = Some(format_internal_name(&cls.internal_name));
        for field in &cls.fields {
            if !field.span.file.is_synthetic()
                && matches_query(&field.name, &query_lower)
                && let Some(location) = span_to_location(analysis, docs, field.span, encoding)
            {
                results.push(SymbolInformation {
                    name: field.name.to_string(),
                    kind: SymbolKind::FIELD,
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: owner_container.clone(),
                });
            }
        }
        for method in &cls.methods {
            if method.is_bridge_or_synthetic()
                || method.span.file.is_synthetic()
                || method.span == cls.name_span
            {
                continue;
            }
            let name = if method.is_constructor() {
                cls_name
            } else {
                method.name.as_str()
            };
            if matches_query(name, &query_lower)
                && let Some(location) = span_to_location(analysis, docs, method.span, encoding)
            {
                results.push(SymbolInformation {
                    name: name.to_string(),
                    kind: if method.is_constructor() {
                        SymbolKind::CONSTRUCTOR
                    } else {
                        SymbolKind::METHOD
                    },
                    tags: None,
                    deprecated: None,
                    location,
                    container_name: owner_container.clone(),
                });
            }
        }
    }

    let _ = Location::new;
    results.truncate(200);
    WorkspaceSymbolResponse::Flat(results)
}

fn matches_query(name: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    name.to_ascii_lowercase().contains(query_lower)
}
