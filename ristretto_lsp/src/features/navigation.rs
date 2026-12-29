//! LSP navigation features: `definition`, `typeDefinition`, `implementation`, `references`,
//! and `documentHighlight`.

use crate::document::DocumentStore;
use crate::features::span_to_location;
use crate::position::{PositionEncoding, position_to_offset, text_range_to_lsp};
use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, GotoDefinitionResponse, Location, Position,
};
use ristretto_compiler::sema::{ClassSymbol, Resolution};
use ristretto_compiler::types::Type;
use ristretto_compiler::{Analysis, FileId};

/// Resolve `textDocument/definition` at `position` in `file`.
#[must_use]
pub fn definition(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<GotoDefinitionResponse> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let span = analysis.definition_at(file, offset)?;
    let location = span_to_location(analysis, docs, span, encoding)?;
    Some(GotoDefinitionResponse::Scalar(location))
}

/// Resolve `textDocument/typeDefinition` (jumps to the declaring class/interface/record of the
/// expression's or local variable's resolved type, when declared in workspace source).
#[must_use]
pub fn type_definition(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<GotoDefinitionResponse> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let symbols = analysis.symbols().for_file(file);

    // 1. Expression type.
    let ty = analysis.type_at(file, offset).or_else(|| {
        let sema = analysis.unit_sema(file)?;
        sema.local_decl_types
            .keys()
            .find(|span| span.file == file && span.range.contains(offset))
            .and_then(|span| sema.get_local_decl_type(*span))
            .cloned()
    })?;

    let internal = match unwrap_element_type(&ty) {
        Type::Class(ct) => ct.internal_name,
        _ => return None,
    };
    let cls = symbols.get_source_class_sym(internal)?;
    let location = span_to_location(analysis, docs, cls.name_span, encoding)?;
    Some(GotoDefinitionResponse::Scalar(location))
}

/// Resolve `textDocument/implementation`:
/// - On a class/interface name -> all workspace subclasses / implementing classes.
/// - On a method declaration or call -> all overriding/implementing methods in subtypes.
#[must_use]
pub fn implementation(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<GotoDefinitionResponse> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let symbols = analysis.symbols().for_file(file);

    // Check if cursor is on a method (declaration or call) -> find overrides in subtypes.
    if let Some((owner, method_name, descriptor)) = method_at_offset(analysis, file, offset) {
        let mut locations = Vec::new();
        for cls in symbols.source_classes_iter() {
            if cls.internal_name == owner {
                continue;
            }
            if is_subtype_of(symbols, cls, owner) {
                for m in &cls.methods {
                    if m.name == method_name
                        && m.descriptor == descriptor
                        && !m.span.file.is_synthetic()
                        && let Some(loc) = span_to_location(analysis, docs, m.span, encoding)
                    {
                        locations.push(loc);
                    }
                }
            }
        }
        return (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations));
    }

    // Otherwise check if cursor points to a type -> find all direct & indirect workspace subtypes.
    let target_span = analysis.definition_at(file, offset)?;
    let target_cls = symbols
        .source_classes_iter()
        .find(|c| c.name_span == target_span)?;
    let target_internal = target_cls.internal_name;

    let mut locations = Vec::new();
    for cls in symbols.source_classes_iter() {
        if cls.internal_name != target_internal
            && is_subtype_of(symbols, cls, target_internal)
            && let Some(loc) = span_to_location(analysis, docs, cls.name_span, encoding)
        {
            locations.push(loc);
        }
    }
    (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
}

/// Resolve `textDocument/references` across all workspace files.
#[must_use]
pub fn references(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    include_declaration: bool,
    encoding: PositionEncoding,
) -> Vec<Location> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let offset = position_to_offset(sf, position, encoding);
    let decl_span = analysis.definition_at(file, offset);
    let mut spans = analysis.references(file, offset);
    if !include_declaration && let Some(decl) = decl_span {
        spans.retain(|s| *s != decl);
    }
    spans
        .into_iter()
        .filter_map(|span| span_to_location(analysis, docs, span, encoding))
        .collect()
}

/// Resolve `textDocument/documentHighlight` (same-file occurrences of symbol under cursor).
#[must_use]
pub fn document_highlights(
    analysis: &Analysis,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Vec<DocumentHighlight> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let offset = position_to_offset(sf, position, encoding);
    let decl_span = analysis.definition_at(file, offset);
    let spans = analysis.references(file, offset);
    spans
        .into_iter()
        .filter(|span| span.file == file)
        .map(|span| {
            let kind = if decl_span == Some(span) {
                DocumentHighlightKind::WRITE
            } else {
                DocumentHighlightKind::READ
            };
            DocumentHighlight {
                range: text_range_to_lsp(sf, span.range, encoding),
                kind: Some(kind),
            }
        })
        .collect()
}

/// Check if `cls` directly or transitively extends or implements `ancestor_internal`.
#[must_use]
pub fn is_subtype_of(
    symbols: &ristretto_compiler::sema::SymbolTable,
    cls: &ClassSymbol,
    ancestor_internal: ristretto_compiler::Symbol,
) -> bool {
    let mut stack = Vec::new();
    let mut visited = ahash::AHashSet::new();
    if let Some(sup) = &cls.super_class {
        stack.push(sup.internal_symbol());
    }
    for iface in &cls.interfaces {
        stack.push(iface.internal_symbol());
    }
    while let Some(cur) = stack.pop() {
        if cur == ancestor_internal {
            return true;
        }
        if !visited.insert(cur) {
            continue;
        }
        if let Some(sym) = symbols.get_class_sym(cur) {
            if let Some(sup) = &sym.super_class {
                stack.push(sup.internal_symbol());
            }
            for iface in &sym.interfaces {
                stack.push(iface.internal_symbol());
            }
        }
    }
    false
}

fn unwrap_element_type(ty: &Type) -> &Type {
    let mut cur = ty;
    while let Type::Array(elem) = cur {
        cur = elem;
    }
    cur
}

fn method_at_offset(
    analysis: &Analysis,
    file: FileId,
    offset: ristretto_compiler::TextSize,
) -> Option<(
    ristretto_compiler::Symbol,
    ristretto_compiler::Symbol,
    ristretto_compiler::Symbol,
)> {
    let symbols = analysis.symbols().for_file(file);
    for cls in symbols.source_classes_iter() {
        if cls.file_id == file {
            for m in &cls.methods {
                if m.span != cls.name_span && m.span.file == file && m.span.range.contains(offset) {
                    return Some((cls.internal_name, m.name, m.descriptor));
                }
            }
        }
    }
    let expr = analysis.innermost_expr_at_offset(file, offset)?;
    let sema = analysis.unit_sema(file)?;
    if let Some(Resolution::Method(m)) = sema.get_resolution(expr.id) {
        return Some((m.owner, m.name, m.descriptor));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_type_definition_primitive_array_and_diamond_subtype() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/N.java",
            "interface Top {}\ninterface Left extends Top {}\ninterface Right extends Top {}\nclass Bottom implements Left, Right {\n    void f() {\n        int p = 1;\n        Bottom[] arr = null;\n        int x = p;\n        Bottom[] y = arr;\n    }\n}\n",
        );
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/N.java"))
            .expect("fid");
        let sf = analysis.file(fid).expect("sf");
        let mut docs = DocumentStore::new();
        docs.register_path(
            std::path::Path::new("/N.java"),
            crate::position::path_to_uri(std::path::Path::new("/N.java")).expect("uri"),
        );

        let text = sf.text.as_str();
        // Primitive type_definition returns None (line 52)
        let p_off = u32::try_from(text.find("= p;").expect("p") + 2).expect("u32");
        let p_pos = crate::position::offset_to_position(sf, p_off, PositionEncoding::Utf16);
        assert!(type_definition(&analysis, &docs, fid, p_pos, PositionEncoding::Utf16).is_none());

        // Array type_definition unwraps Type::Array (line 204)
        let arr_off = u32::try_from(text.find("= arr;").expect("arr") + 2).expect("u32");
        let arr_pos = crate::position::offset_to_position(sf, arr_off, PositionEncoding::Utf16);
        assert!(type_definition(&analysis, &docs, fid, arr_pos, PositionEncoding::Utf16).is_some());

        // Diamond inheritance hits visited-set deduplication in is_subtype_of (line 186)
        let symbols = analysis.symbols();
        let bottom = symbols.get_class("Bottom").expect("Bottom");
        assert!(!is_subtype_of(
            symbols,
            &bottom,
            ristretto_compiler::Symbol::intern("Other")
        ));
    }
}
