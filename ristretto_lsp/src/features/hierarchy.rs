//! LSP Call Hierarchy (`prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`) and
//! Type Hierarchy (`prepareTypeHierarchy`, `supertypes`, `subtypes`).

use crate::document::DocumentStore;
use crate::features::format_internal_name;
use crate::position::{PositionEncoding, position_to_offset, text_range_to_lsp};
use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, Position, Range,
    SymbolKind, TypeHierarchyItem,
};
use ristretto_compiler::ast::{CompilationUnitKind, ExprKind, MemberDecl, TypeDecl};
use ristretto_compiler::sema::{ClassKind, ClassSymbol, Resolution};
use ristretto_compiler::{Analysis, FileId, Span, TextRange};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CallItemData {
    owner: String,
    method: String,
    descriptor: String,
    file_path: String,
    decl_start: u32,
    decl_end: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TypeItemData {
    internal_name: String,
}

/// Prepare call hierarchy item for the method/constructor at `position` in `file`.
#[must_use]
pub fn prepare_call_hierarchy(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<Vec<CallHierarchyItem>> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let target_span = analysis.definition_at(file, offset)?;
    if target_span.file.is_synthetic() {
        return None;
    }
    let item = call_item_for_method_span(analysis, docs, target_span, encoding)?;
    Some(vec![item])
}

/// Compute incoming calls (callers invoking `item`) across all workspace files.
#[must_use]
pub fn incoming_calls(
    analysis: &Analysis,
    docs: &DocumentStore,
    item: &CallHierarchyItem,
    encoding: PositionEncoding,
) -> Vec<CallHierarchyIncomingCall> {
    let Some(data) = item
        .data
        .as_ref()
        .and_then(|d| serde_json::from_value::<CallItemData>(d.clone()).ok())
    else {
        return Vec::new();
    };
    let Some(target_file_id) = analysis.file_id(std::path::Path::new(&data.file_path)) else {
        return Vec::new();
    };
    let target_span = Span::new(
        target_file_id,
        TextRange::new(data.decl_start, data.decl_end),
    );

    let mut grouped: BTreeMap<(FileId, u32, u32), (CallHierarchyItem, Vec<Range>)> =
        BTreeMap::new();

    for sf in analysis.files() {
        let fid = sf.id;
        let Some(unit) = analysis.unit(fid) else {
            continue;
        };
        let Some(sema) = analysis.unit_sema(fid) else {
            continue;
        };
        for expr in &unit.arena.exprs {
            let Some(Resolution::Method(m)) = sema.get_resolution(expr.id) else {
                continue;
            };
            if m.decl_span != target_span {
                continue;
            }
            let Some(caller_span) = enclosing_method_name_span(unit, expr.span.range.start) else {
                continue;
            };
            let Some(caller_item) =
                call_item_for_method_span(analysis, docs, caller_span, encoding)
            else {
                continue;
            };
            let call_range = match &expr.kind {
                ExprKind::MethodCall(id) => {
                    text_range_to_lsp(sf, unit.arena.method_call(*id).name.span.range, encoding)
                }
                _ => text_range_to_lsp(sf, expr.span.range, encoding),
            };
            let key = (
                caller_span.file,
                caller_span.range.start,
                caller_span.range.end,
            );
            grouped
                .entry(key)
                .or_insert_with(|| (caller_item, Vec::new()))
                .1
                .push(call_range);
        }
    }

    grouped
        .into_values()
        .map(|(from, from_ranges)| CallHierarchyIncomingCall { from, from_ranges })
        .collect()
}

/// Compute outgoing calls made from inside `item`'s body.
#[must_use]
pub fn outgoing_calls(
    analysis: &Analysis,
    docs: &DocumentStore,
    item: &CallHierarchyItem,
    encoding: PositionEncoding,
) -> Vec<CallHierarchyOutgoingCall> {
    let Some(data) = item
        .data
        .as_ref()
        .and_then(|d| serde_json::from_value::<CallItemData>(d.clone()).ok())
    else {
        return Vec::new();
    };
    let Some(fid) = analysis.file_id(std::path::Path::new(&data.file_path)) else {
        return Vec::new();
    };
    let Some(sf) = analysis.file(fid) else {
        return Vec::new();
    };
    let Some(unit) = analysis.unit(fid) else {
        return Vec::new();
    };
    let Some(sema) = analysis.unit_sema(fid) else {
        return Vec::new();
    };
    let Some(body_range) = enclosing_method_full_range(unit, data.decl_start) else {
        return Vec::new();
    };

    let mut grouped: BTreeMap<(FileId, u32, u32), (CallHierarchyItem, Vec<Range>)> =
        BTreeMap::new();
    for expr in &unit.arena.exprs {
        if !body_range.contains(expr.span.range.start) {
            continue;
        }
        let Some(Resolution::Method(m)) = sema.get_resolution(expr.id) else {
            continue;
        };
        if m.decl_span.file.is_synthetic() {
            continue;
        }
        let Some(callee_item) = call_item_for_method_span(analysis, docs, m.decl_span, encoding)
        else {
            continue;
        };
        let call_range = match &expr.kind {
            ExprKind::MethodCall(id) => {
                text_range_to_lsp(sf, unit.arena.method_call(*id).name.span.range, encoding)
            }
            _ => text_range_to_lsp(sf, expr.span.range, encoding),
        };
        let key = (
            m.decl_span.file,
            m.decl_span.range.start,
            m.decl_span.range.end,
        );
        grouped
            .entry(key)
            .or_insert_with(|| (callee_item, Vec::new()))
            .1
            .push(call_range);
    }

    grouped
        .into_values()
        .map(|(to, from_ranges)| CallHierarchyOutgoingCall { to, from_ranges })
        .collect()
}

/// Prepare type hierarchy item for the class/interface/enum/record at `position` in `file`.
#[must_use]
pub fn prepare_type_hierarchy(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<Vec<TypeHierarchyItem>> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let symbols = analysis.symbols().for_file(file);

    // Try definition_at -> workspace class declaration.
    if let Some(def_span) = analysis.definition_at(file, offset)
        && let Some(cls) = symbols
            .source_classes_iter()
            .find(|c| c.name_span == def_span)
    {
        return type_item_for_class(analysis, docs, cls, encoding).map(|item| vec![item]);
    }

    // Fallback: expression's resolved type (if declared in workspace source).
    if let Some(ristretto_compiler::types::Type::Class(ct)) = analysis.type_at(file, offset)
        && let Some(cls) = symbols.get_source_class_sym(ct.internal_name)
    {
        return type_item_for_class(analysis, docs, cls, encoding).map(|item| vec![item]);
    }
    None
}

/// Return direct supertypes (superclass and interfaces declared in workspace) of `item`.
#[must_use]
pub fn supertypes(
    analysis: &Analysis,
    docs: &DocumentStore,
    item: &TypeHierarchyItem,
    encoding: PositionEncoding,
) -> Vec<TypeHierarchyItem> {
    let Some(data) = item
        .data
        .as_ref()
        .and_then(|d| serde_json::from_value::<TypeItemData>(d.clone()).ok())
    else {
        return Vec::new();
    };
    let symbols = analysis.symbols();
    let Some(cls) = symbols.get_class(&data.internal_name) else {
        return Vec::new();
    };
    let mut parents = Vec::new();
    if let Some(sup) = &cls.super_class
        && let Some(sup_cls) = symbols.get_source_class_sym(sup.internal_symbol())
        && let Some(item) = type_item_for_class(analysis, docs, sup_cls, encoding)
    {
        parents.push(item);
    }
    for iface in &cls.interfaces {
        if let Some(iface_cls) = symbols.get_source_class_sym(iface.internal_symbol())
            && let Some(item) = type_item_for_class(analysis, docs, iface_cls, encoding)
        {
            parents.push(item);
        }
    }
    parents
}

/// Return direct subtypes (workspace classes/interfaces extending or implementing `item`).
#[must_use]
pub fn subtypes(
    analysis: &Analysis,
    docs: &DocumentStore,
    item: &TypeHierarchyItem,
    encoding: PositionEncoding,
) -> Vec<TypeHierarchyItem> {
    let Some(data) = item
        .data
        .as_ref()
        .and_then(|d| serde_json::from_value::<TypeItemData>(d.clone()).ok())
    else {
        return Vec::new();
    };
    let target = ristretto_compiler::Symbol::intern(&data.internal_name);
    let mut children = Vec::new();
    for cls in analysis.symbols().source_classes_iter() {
        let is_direct_child = cls
            .super_class
            .as_ref()
            .is_some_and(|s| s.internal_symbol() == target)
            || cls.interfaces.iter().any(|i| i.internal_symbol() == target);
        if is_direct_child
            && let Some(child_item) = type_item_for_class(analysis, docs, cls, encoding)
        {
            children.push(child_item);
        }
    }
    children
}

fn call_item_for_method_span(
    analysis: &Analysis,
    docs: &DocumentStore,
    span: Span,
    encoding: PositionEncoding,
) -> Option<CallHierarchyItem> {
    let sf = analysis.file(span.file)?;
    let uri = docs.uri_for_path(sf.path())?;
    let symbols = analysis.symbols().for_file(span.file);

    for cls in symbols.source_classes_iter() {
        if cls.file_id != span.file {
            continue;
        }
        for m in &cls.methods {
            if m.span == span {
                let name = if m.is_constructor() {
                    cls.simple_name.as_str().to_string()
                } else {
                    m.name.as_str().to_string()
                };
                let full_range = analysis
                    .unit(span.file)
                    .and_then(|u| enclosing_method_full_range(u, span.range.start))
                    .unwrap_or(span.range);
                let data = CallItemData {
                    owner: cls.internal_name.as_str().to_string(),
                    method: m.name.as_str().to_string(),
                    descriptor: m.descriptor.as_str().to_string(),
                    file_path: sf.path().to_string_lossy().into_owned(),
                    decl_start: span.range.start,
                    decl_end: span.range.end,
                };
                return Some(CallHierarchyItem {
                    name,
                    kind: if m.is_constructor() {
                        SymbolKind::CONSTRUCTOR
                    } else {
                        SymbolKind::METHOD
                    },
                    tags: None,
                    detail: Some(format_internal_name(&cls.internal_name)),
                    uri,
                    range: text_range_to_lsp(sf, full_range, encoding),
                    selection_range: text_range_to_lsp(sf, span.range, encoding),
                    data: serde_json::to_value(data).ok(),
                });
            }
        }
    }
    None
}

fn type_item_for_class(
    analysis: &Analysis,
    docs: &DocumentStore,
    cls: &ClassSymbol,
    encoding: PositionEncoding,
) -> Option<TypeHierarchyItem> {
    if !cls.is_source || cls.is_compact_source || cls.name_span.file.is_synthetic() {
        return None;
    }
    let sf = analysis.file(cls.file_id)?;
    let uri = docs.uri_for_path(sf.path())?;
    let kind = match cls.kind {
        ClassKind::Class | ClassKind::Record => SymbolKind::CLASS,
        ClassKind::Interface | ClassKind::Annotation => SymbolKind::INTERFACE,
        ClassKind::Enum => SymbolKind::ENUM,
    };
    let data = TypeItemData {
        internal_name: cls.internal_name.as_str().to_string(),
    };
    Some(TypeHierarchyItem {
        name: cls.simple_name.as_str().to_string(),
        kind,
        tags: None,
        detail: (!cls.package.is_empty()).then(|| cls.package.replace('/', ".")),
        uri,
        range: text_range_to_lsp(sf, cls.span.range, encoding),
        selection_range: text_range_to_lsp(sf, cls.name_span.range, encoding),
        data: serde_json::to_value(data).ok(),
    })
}

fn enclosing_method_name_span(
    unit: &ristretto_compiler::ast::CompilationUnit,
    offset: u32,
) -> Option<Span> {
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => types
            .iter()
            .find_map(|t| find_method_name_in_type(t, offset)),
        CompilationUnitKind::CompactSourceFile(members) => members
            .iter()
            .find_map(|m| find_method_name_in_member(m, offset)),
        CompilationUnitKind::Modular(_) => None,
    }
}

fn find_method_name_in_type(decl: &TypeDecl, offset: u32) -> Option<Span> {
    if !decl.span().range.contains(offset) {
        return None;
    }
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return None,
    };
    members
        .iter()
        .find_map(|m| find_method_name_in_member(m, offset))
}

fn find_method_name_in_member(member: &MemberDecl, offset: u32) -> Option<Span> {
    match member {
        MemberDecl::Method(m) if m.span.range.contains(offset) => Some(m.name.span),
        MemberDecl::Constructor(c) if c.span.range.contains(offset) => Some(c.name.span),
        MemberDecl::CompactConstructor(c) if c.span.range.contains(offset) => Some(c.name.span),
        MemberDecl::Type(t) => find_method_name_in_type(t, offset),
        _ => None,
    }
}

fn enclosing_method_full_range(
    unit: &ristretto_compiler::ast::CompilationUnit,
    offset: u32,
) -> Option<TextRange> {
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => types
            .iter()
            .find_map(|t| find_method_range_in_type(t, offset)),
        CompilationUnitKind::CompactSourceFile(members) => members
            .iter()
            .find_map(|m| find_method_range_in_member(m, offset)),
        CompilationUnitKind::Modular(_) => None,
    }
}

fn find_method_range_in_type(decl: &TypeDecl, offset: u32) -> Option<TextRange> {
    if !decl.span().range.contains(offset) {
        return None;
    }
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return None,
    };
    members
        .iter()
        .find_map(|m| find_method_range_in_member(m, offset))
}

fn find_method_range_in_member(member: &MemberDecl, offset: u32) -> Option<TextRange> {
    match member {
        MemberDecl::Method(m) if m.span.range.contains(offset) => Some(m.span.range),
        MemberDecl::Constructor(c) if c.span.range.contains(offset) => Some(c.span.range),
        MemberDecl::CompactConstructor(c) if c.span.range.contains(offset) => Some(c.span.range),
        MemberDecl::Type(t) => find_method_range_in_type(t, offset),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_call_and_type_hierarchy_edge_cases() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/H.java",
            "class H {\n    static void leaf() {}\n    H() { leaf(); }\n    Runnable fieldRef = H::leaf;\n    record Rec(int x) { Rec { leaf(); } }\n    interface I { default void m() { leaf(); } }\n    enum E { A; void e() { leaf(); } }\n    @interface Ann {}\n}\n",
        );
        ws.set_file(
            "/Compact.java",
            "void helper() {}\nvoid main() { helper(); }\n",
        );
        ws.set_file("/module-info.java", "module demo {}\n");

        let analysis = ws.analysis();
        let mut docs = DocumentStore::new();
        for p in ["/H.java", "/Compact.java", "/module-info.java"] {
            let path = std::path::Path::new(p);
            docs.register_path(path, crate::position::path_to_uri(path).expect("uri"));
        }

        let hid = analysis
            .file_id(std::path::Path::new("/H.java"))
            .expect("hid");
        let hsf = analysis.file(hid).expect("hsf");
        let htext = hsf.text.as_str();
        let leaf_off = u32::try_from(htext.find("leaf()").expect("leaf")).expect("u32");
        let leaf_pos = crate::position::offset_to_position(hsf, leaf_off, PositionEncoding::Utf16);

        let items =
            prepare_call_hierarchy(&analysis, &docs, hid, leaf_pos, PositionEncoding::Utf16)
                .expect("call item");
        let leaf_item = items.first().expect("leaf item");
        let incoming = incoming_calls(&analysis, &docs, leaf_item, PositionEncoding::Utf16);
        assert_ne!(incoming, Vec::new());

        // Outgoing calls from constructor
        let ctor_off = u32::try_from(htext.find("H()").expect("ctor")).expect("u32");
        let ctor_pos = crate::position::offset_to_position(hsf, ctor_off, PositionEncoding::Utf16);
        if let Some(ctor_items) =
            prepare_call_hierarchy(&analysis, &docs, hid, ctor_pos, PositionEncoding::Utf16)
            && let Some(first) = ctor_items.first()
        {
            let _ = outgoing_calls(&analysis, &docs, first, PositionEncoding::Utf16);
        }

        // Invalid / missing data and unknown file_path in incoming_calls / outgoing_calls
        let mut bad_item = leaf_item.clone();
        bad_item.data = None;
        assert_eq!(
            incoming_calls(&analysis, &docs, &bad_item, PositionEncoding::Utf16),
            Vec::new()
        );
        assert_eq!(
            outgoing_calls(&analysis, &docs, &bad_item, PositionEncoding::Utf16),
            Vec::new()
        );

        bad_item.data = Some(serde_json::json!({
            "owner": "H", "method": "leaf", "descriptor": "()V",
            "file_path": "/nonexistent.java", "decl_start": 0, "decl_end": 1
        }));
        assert_eq!(
            incoming_calls(&analysis, &docs, &bad_item, PositionEncoding::Utf16),
            Vec::new()
        );
        assert_eq!(
            outgoing_calls(&analysis, &docs, &bad_item, PositionEncoding::Utf16),
            Vec::new()
        );

        // Compact source file & module-info enclosing_method_name_span
        let cid = analysis
            .file_id(std::path::Path::new("/Compact.java"))
            .expect("cid");
        let mid = analysis
            .file_id(std::path::Path::new("/module-info.java"))
            .expect("mid");
        let cunit = analysis.unit(cid).expect("cunit");
        let munit = analysis.unit(mid).expect("munit");
        assert!(enclosing_method_name_span(munit, 0).is_none());
        let _ = enclosing_method_name_span(cunit, 20);
    }
}
