//! LSP `textDocument/completion` provider.
//!
//! Supports member completion (including partial prefixes after `.`), package/import completion,
//! in-scope locals/parameters/fields/methods, workspace/`java.lang`/classpath types (with
//! auto-import edits), and version-appropriate Java keywords.

use crate::features::{format_internal_name, is_implicit_java_lang};
use crate::position::{PositionEncoding, position_to_offset, text_range_to_lsp};
use ahash::AHashSet;
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionResponse, Documentation,
    InsertTextFormat, MarkupContent, MarkupKind, Position, Range, TextEdit,
};
use ristretto_compiler::ast::{
    CompilationUnit, CompilationUnitKind, ExprKind, MemberDecl, TypeDecl,
};
use ristretto_compiler::sema::{ClassKind, Resolution};
use ristretto_compiler::types::Type;
use ristretto_compiler::{Analysis, CompletionKind, FileId, SourceVersion, TextSize};

/// Compute LSP completion candidates at `position` in `file`.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Dispatches import, member-dot, and general scope completion contexts cleanly"
)]
pub fn completions(
    analysis: &Analysis,
    file: FileId,
    position: Position,
    source_version: SourceVersion,
    encoding: PositionEncoding,
) -> CompletionResponse {
    let Some(sf) = analysis.file(file) else {
        return CompletionResponse::Array(Vec::new());
    };
    let offset = position_to_offset(sf, position, encoding);
    let text = sf.text.as_str();
    let byte_off = (offset as usize).min(text.len());
    let before = text.get(..byte_off).unwrap_or("");

    // Current identifier prefix being typed (UTF-8 safe).
    let prefix_start = before
        .char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .map_or(0, |(idx, c)| idx + c.len_utf8());
    let prefix = before.get(prefix_start..).unwrap_or("");
    let prefix_lower = prefix.to_ascii_lowercase();

    // 1. Check `import ...` line context.
    let current_line_start = before.rfind('\n').map_or(0, |idx| idx + 1);
    let line_before = before.get(current_line_start..).unwrap_or("").trim_start();
    if let Some(after_import) = line_before.strip_prefix("import ") {
        let after_import = after_import
            .strip_prefix("static ")
            .unwrap_or(after_import)
            .trim_start();
        let items = import_completions(analysis, after_import, &prefix_lower);
        return CompletionResponse::List(CompletionList {
            is_incomplete: false,
            items,
        });
    }

    // 2. Check member completion after `.` (supports both `s.` and `s.len`).
    let before_ident = before.get(..prefix_start).unwrap_or("").trim_end();
    if let Some(before_dot) = before_ident.strip_suffix('.') {
        let items = dot_member_completions(analysis, file, before_dot, &prefix_lower);
        return CompletionResponse::List(CompletionList {
            is_incomplete: false,
            items,
        });
    }

    // 3. General expression/type scope completion:
    //    (a) in-scope locals & parameters
    //    (b) enclosing class fields & methods (including inherited)
    //    (c) workspace source classes
    //    (d) explicitly imported & `java.lang` classes
    //    (e) classpath classes matching a >= 2-char prefix (with auto-import TextEdit!)
    //    (f) Java keywords (version-appropriate)
    let mut items = Vec::new();
    let mut seen: AHashSet<(String, Option<String>)> = AHashSet::new();

    if let Some(unit) = analysis.unit(file) {
        collect_local_completions(
            analysis,
            file,
            unit,
            offset,
            &prefix_lower,
            &mut seen,
            &mut items,
        );
        collect_enclosing_member_completions(
            analysis,
            file,
            offset,
            &prefix_lower,
            &mut seen,
            &mut items,
        );
    }

    let symbols = analysis.symbols().for_file(file);

    let mut existing_imports = AHashSet::new();
    let mut current_pkg = String::new();
    if let Some(unit) = analysis.unit(file) {
        if let Some(pkg) = &unit.package {
            current_pkg = pkg.name.to_dotted();
        }
        for imp in &unit.imports {
            existing_imports.insert(imp.name.to_dotted());
        }
    }
    let make_import_edit = |fqn: &str| -> TextEdit {
        analysis.unit(file).map_or_else(
            || TextEdit {
                range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                new_text: format!("import {fqn};\n"),
            },
            |unit| import_insertion_edit(sf, unit, encoding, fqn),
        )
    };

    // Workspace source classes (with auto-import edits for classes in other packages).
    for cls in symbols.source_classes_iter() {
        let simple = cls.simple_name.as_str();
        if simple.is_empty() || cls.is_compact_source || !matches_prefix(simple, &prefix_lower) {
            continue;
        }
        let fqn = format_internal_name(&cls.internal_name);
        if seen.insert((simple.to_string(), Some(fqn.clone()))) {
            let cls_pkg = cls.package.replace('/', ".");
            let needs_import =
                !cls_pkg.is_empty() && cls_pkg != current_pkg && !existing_imports.contains(&fqn);
            let additional_text_edits = needs_import.then(|| vec![make_import_edit(&fqn)]);
            items.push(CompletionItem {
                label: simple.to_string(),
                kind: Some(class_kind_to_completion(cls.kind)),
                detail: Some(fqn.clone()),
                documentation: needs_import.then(|| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: format!("Auto-import `{fqn}`"),
                    })
                }),
                additional_text_edits,
                sort_text: Some(format!("2_{simple}")),
                ..CompletionItem::default()
            });
        }
    }

    // `java.lang` public standard classes (always implicitly imported).
    for internal in symbols.classpath.list_package_classes("java/lang") {
        let simple = internal.rsplit('/').next().unwrap_or(&internal);
        if simple.contains('$') || !matches_prefix(simple, &prefix_lower) {
            continue;
        }
        if symbols
            .get_class(&internal)
            .is_some_and(|cls| (cls.access_flags & 0x0001) == 0)
        {
            continue;
        }
        let fqn = format_internal_name(&internal);
        if seen.insert((simple.to_string(), Some(fqn.clone()))) {
            items.push(CompletionItem {
                label: simple.to_string(),
                kind: Some(CompletionItemKind::CLASS),
                detail: Some(fqn),
                sort_text: Some(format!("3_{simple}")),
                ..CompletionItem::default()
            });
        }
    }

    // Java 25 compact source file implicit `java.base` / `IO` helpers.
    if source_version >= SourceVersion::Java25
        && analysis
            .unit(file)
            .is_some_and(|u| matches!(u.kind, CompilationUnitKind::CompactSourceFile(_)))
    {
        for pkg in ["java/util", "java/io"] {
            for internal in symbols.classpath.list_package_classes(pkg) {
                let simple = internal.rsplit('/').next().unwrap_or(&internal);
                if simple.contains('$') || !matches_prefix(simple, &prefix_lower) {
                    continue;
                }
                if symbols
                    .get_class(&internal)
                    .is_some_and(|cls| (cls.access_flags & 0x0001) == 0)
                {
                    continue;
                }
                let fqn = format_internal_name(&internal);
                if seen.insert((simple.to_string(), Some(fqn.clone()))) {
                    items.push(CompletionItem {
                        label: simple.to_string(),
                        kind: Some(CompletionItemKind::CLASS),
                        detail: Some(fqn),
                        sort_text: Some(format!("3_{simple}")),
                        ..CompletionItem::default()
                    });
                }
            }
        }
    }

    // Auto-import classpath type search when the user has typed at least 2 characters.
    let mut is_incomplete = false;
    if prefix.len() >= 2 {
        let candidates = symbols
            .classpath
            .search_classes_by_simple_name(prefix, false, 40);
        if candidates.len() >= 40 {
            is_incomplete = true;
        }
        for internal in candidates {
            let simple = internal.rsplit('/').next().unwrap_or(&internal);
            let fqn = format_internal_name(&internal);
            if !seen.insert((simple.to_string(), Some(fqn.clone()))) {
                continue;
            }
            let already_imported = is_implicit_java_lang(&fqn)
                || !fqn.contains('.')
                || existing_imports.contains(&fqn);
            let additional_text_edits = if already_imported {
                None
            } else {
                Some(vec![make_import_edit(&fqn)])
            };
            items.push(CompletionItem {
                label: simple.to_string(),
                kind: Some(CompletionItemKind::CLASS),
                detail: Some(fqn.clone()),
                documentation: (!already_imported).then(|| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: format!("Auto-import `{fqn}`"),
                    })
                }),
                additional_text_edits,
                sort_text: Some(format!("4_{simple}")),
                ..CompletionItem::default()
            });
        }
    }

    // Java keywords appropriate for `source_version`.
    for kw in java_keywords(source_version) {
        if matches_prefix(kw, &prefix_lower) && seen.insert(((*kw).to_string(), None)) {
            items.push(CompletionItem {
                label: (*kw).to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                sort_text: Some(format!("5_{kw}")),
                ..CompletionItem::default()
            });
        }
    }

    CompletionResponse::List(CompletionList {
        is_incomplete,
        items,
    })
}

fn dot_member_completions(
    analysis: &Analysis,
    file: FileId,
    before_dot: &str,
    prefix_lower: &str,
) -> Vec<CompletionItem> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let Some(sema) = analysis.unit_sema(file) else {
        return Vec::new();
    };
    let probe_offset = u32::try_from(before_dot.trim_end().len().saturating_sub(1)).unwrap_or(0);

    // Try package prefix completion first (e.g. `java.util.`).
    let qualified_chain = extract_qualified_chain(before_dot.trim_end());
    let symbols = analysis.symbols().for_file(file);
    if !qualified_chain.is_empty() {
        let internal_pkg = qualified_chain.replace('.', "/");
        if symbols.classpath.has_package_prefix(&internal_pkg)
            || symbols.classpath.has_package(&internal_pkg)
        {
            // Only return package items if the chain isn't also a resolved local/field/class expression.
            let is_expr_value = analysis
                .innermost_expr_at_offset(file, probe_offset)
                .is_some_and(|e| {
                    matches!(
                        sema.get_resolution(e.id),
                        Some(
                            Resolution::Local { .. }
                                | Resolution::Field { .. }
                                | Resolution::Method(_)
                                | Resolution::Type(_)
                        )
                    )
                });
            if !is_expr_value {
                return package_segment_completions(analysis, &internal_pkg, prefix_lower);
            }
        }
    }

    if let Some(recv_expr) = analysis.innermost_expr_at_offset(file, probe_offset) {
        let recv_ty = sema.get_type(recv_expr.id);
        let is_static_only = matches!(sema.get_resolution(recv_expr.id), Some(Resolution::Type(_)));
        let is_super = matches!(recv_expr.kind, ExprKind::Super(_));
        if let Type::Class(ct) = recv_ty {
            let caller = analysis
                .enclosing_class_at(file, probe_offset)
                .unwrap_or_default();
            let raw = analysis.member_completions_for(file, ct, &caller, is_static_only, is_super);
            return convert_compiler_completions(raw, prefix_lower);
        }
        if matches!(recv_ty, Type::Array(_)) && matches_prefix("length", prefix_lower) {
            return vec![CompletionItem {
                label: "length".to_string(),
                kind: Some(CompletionItemKind::FIELD),
                detail: Some("int".to_string()),
                sort_text: Some("0_length".to_string()),
                ..CompletionItem::default()
            }];
        }
    }

    // Fallback: look up static class directly by simple/qualified name if expression had syntax errors.
    if !qualified_chain.is_empty() {
        let resolved_cls = resolve_type_by_name(analysis, file, &qualified_chain);
        if let Some(cls) = resolved_cls {
            let ct = ristretto_compiler::sema::env::default_class_type_with_owner(symbols, &cls);
            let caller = analysis
                .enclosing_class_at(file, probe_offset)
                .unwrap_or_default();
            let raw = analysis.member_completions_for(file, &ct, &caller, true, false);
            return convert_compiler_completions(raw, prefix_lower);
        }
    }

    let _ = sf;
    Vec::new()
}

fn import_completions(
    analysis: &Analysis,
    after_import: &str,
    prefix_lower: &str,
) -> Vec<CompletionItem> {
    let pkg_prefix = after_import
        .rsplit_once('.')
        .map_or("", |(left, _)| left)
        .replace('.', "/");
    package_segment_completions(analysis, &pkg_prefix, prefix_lower)
}

fn package_segment_completions(
    analysis: &Analysis,
    pkg_internal: &str,
    prefix_lower: &str,
) -> Vec<CompletionItem> {
    let cp = &analysis.symbols().classpath;
    let mut items = Vec::new();
    for sub in cp.list_subpackages(pkg_internal) {
        if matches_prefix(&sub, prefix_lower) {
            items.push(CompletionItem {
                label: sub.clone(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some("package".to_string()),
                sort_text: Some(format!("0_{sub}")),
                ..CompletionItem::default()
            });
        }
    }
    if !pkg_internal.is_empty() {
        for internal in cp.list_package_classes(pkg_internal) {
            let simple = internal.rsplit('/').next().unwrap_or(&internal);
            if simple.contains('$') || !matches_prefix(simple, prefix_lower) {
                continue;
            }
            items.push(CompletionItem {
                label: simple.to_string(),
                kind: Some(CompletionItemKind::CLASS),
                detail: Some(format_internal_name(&internal)),
                sort_text: Some(format!("1_{simple}")),
                ..CompletionItem::default()
            });
        }
    }
    items
}

fn collect_local_completions(
    analysis: &Analysis,
    file: FileId,
    unit: &CompilationUnit,
    offset: TextSize,
    prefix_lower: &str,
    seen: &mut AHashSet<(String, Option<String>)>,
    items: &mut Vec<CompletionItem>,
) {
    let Some(sf) = analysis.file(file) else {
        return;
    };
    let Some(sema) = analysis.unit_sema(file) else {
        return;
    };
    let text = sf.text.as_str();

    // Collect local variable & parameter declarations whose span precedes `offset` within the
    // enclosing method/constructor/initializer block.
    let enclosing_range = find_enclosing_callable_range(unit, offset);
    for span in sema.local_decl_types.keys() {
        if span.file != file || span.range.start > offset {
            continue;
        }
        if let Some(enc) = enclosing_range
            && !enc.contains(span.range.start)
        {
            continue;
        }
        let Some(ty) = sema.get_local_decl_type(*span) else {
            continue;
        };
        let Some(name) = span.range.slice(text) else {
            continue;
        };
        if name.is_empty() || name == "_" || !matches_prefix(name, prefix_lower) {
            continue;
        }
        let detail = ty.to_string();
        if seen.insert((name.to_string(), Some(detail.clone()))) {
            items.push(CompletionItem {
                label: name.to_string(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some(detail),
                sort_text: Some(format!("0_{name}")),
                ..CompletionItem::default()
            });
        }
    }
}

fn find_enclosing_callable_range(
    unit: &CompilationUnit,
    offset: TextSize,
) -> Option<ristretto_compiler::TextRange> {
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            types.iter().find_map(|t| find_callable_in_type(t, offset))
        }
        CompilationUnitKind::CompactSourceFile(members) => members
            .iter()
            .find_map(|m| find_callable_in_member(m, offset)),
        CompilationUnitKind::Modular(_) => None,
    }
}

fn find_callable_in_type(
    decl: &TypeDecl,
    offset: TextSize,
) -> Option<ristretto_compiler::TextRange> {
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
        .find_map(|m| find_callable_in_member(m, offset))
}

fn find_callable_in_member(
    member: &MemberDecl,
    offset: TextSize,
) -> Option<ristretto_compiler::TextRange> {
    match member {
        MemberDecl::Method(m) if m.span.range.contains(offset) => Some(m.span.range),
        MemberDecl::Constructor(c) if c.span.range.contains(offset) => Some(c.span.range),
        MemberDecl::CompactConstructor(c) if c.span.range.contains(offset) => Some(c.span.range),
        MemberDecl::Initializer { span, .. } if span.range.contains(offset) => Some(span.range),
        MemberDecl::Type(t) => find_callable_in_type(t, offset),
        _ => None,
    }
}

fn collect_enclosing_member_completions(
    analysis: &Analysis,
    file: FileId,
    offset: TextSize,
    prefix_lower: &str,
    seen: &mut AHashSet<(String, Option<String>)>,
    items: &mut Vec<CompletionItem>,
) {
    let symbols = analysis.symbols().for_file(file);
    let enclosing_name = analysis.enclosing_class_at(file, offset).or_else(|| {
        symbols
            .class_arena
            .iter()
            .find(|c| c.file_id == file && c.is_compact_source)
            .map(|c| c.internal_name.as_str().to_string())
    });
    let Some(enclosing_name) = enclosing_name else {
        return;
    };
    let Some(cls) = symbols.get_class(&enclosing_name) else {
        return;
    };
    let ct = ristretto_compiler::sema::env::default_class_type_with_owner(symbols, &cls);
    let raw = analysis.member_completions_for(file, &ct, &enclosing_name, false, false);
    for item in convert_compiler_completions(raw, prefix_lower) {
        if seen.insert((item.label.clone(), item.detail.clone())) {
            items.push(CompletionItem {
                sort_text: Some(format!("1_{}", item.label)),
                ..item
            });
        }
    }
}

fn convert_compiler_completions(
    raw: Vec<ristretto_compiler::CompletionItem>,
    prefix_lower: &str,
) -> Vec<CompletionItem> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        if !matches_prefix(&item.label, prefix_lower) {
            continue;
        }
        let kind = match item.kind {
            CompletionKind::Variable => CompletionItemKind::VARIABLE,
            CompletionKind::Field => CompletionItemKind::FIELD,
            CompletionKind::Method => CompletionItemKind::METHOD,
            CompletionKind::Class => CompletionItemKind::CLASS,
            CompletionKind::Keyword => CompletionItemKind::KEYWORD,
        };
        let (insert_text, insert_text_format) = if item.kind == CompletionKind::Method {
            let zero_args = item.detail.as_deref().is_some_and(|d| d.starts_with("()"));
            if zero_args {
                (
                    Some(format!("{}()", item.label)),
                    Some(InsertTextFormat::PLAIN_TEXT),
                )
            } else {
                (
                    Some(format!("{}($0)", item.label)),
                    Some(InsertTextFormat::SNIPPET),
                )
            }
        } else {
            (None, None)
        };
        let rank = match item.kind {
            CompletionKind::Variable => '0',
            CompletionKind::Field => '1',
            CompletionKind::Method => '2',
            CompletionKind::Class => '3',
            CompletionKind::Keyword => '4',
        };
        out.push(CompletionItem {
            label: item.label.clone(),
            kind: Some(kind),
            detail: item.detail,
            insert_text,
            insert_text_format,
            sort_text: Some(format!("{rank}_{}", item.label)),
            ..CompletionItem::default()
        });
    }
    out
}

fn resolve_type_by_name(
    analysis: &Analysis,
    file: FileId,
    name: &str,
) -> Option<std::sync::Arc<ristretto_compiler::sema::ClassSymbol>> {
    let symbols = analysis.symbols().for_file(file);
    let internal = name.replace('.', "/");
    if let Some(cls) = symbols.get_class(&internal) {
        return Some(cls);
    }
    if let Some(cls) = symbols.get_class(&format!("java/lang/{name}")) {
        return Some(cls);
    }
    if let Some(unit) = analysis.unit(file) {
        for imp in &unit.imports {
            if imp
                .name
                .parts
                .last()
                .is_some_and(|p| p.name.as_str() == name)
                && let Some(cls) = symbols.get_class(&imp.name.to_internal())
            {
                return Some(cls);
            }
        }
        if let Some(pkg) = &unit.package {
            let candidate = format!("{}/{name}", pkg.name.to_internal());
            if let Some(cls) = symbols.get_class(&candidate) {
                return Some(cls);
            }
        }
    }
    None
}

fn extract_qualified_chain(before_dot: &str) -> String {
    let bytes = before_dot.as_bytes();
    let mut start = bytes.len();
    while start > 0 {
        let b = bytes.get(start - 1).copied().unwrap_or(0);
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    before_dot.get(start..).unwrap_or("").to_string()
}

fn matches_prefix(candidate: &str, prefix_lower: &str) -> bool {
    if prefix_lower.is_empty() {
        return true;
    }
    candidate.to_ascii_lowercase().starts_with(prefix_lower)
}

const fn class_kind_to_completion(kind: ClassKind) -> CompletionItemKind {
    match kind {
        ClassKind::Class | ClassKind::Record | ClassKind::Annotation => CompletionItemKind::CLASS,
        ClassKind::Interface => CompletionItemKind::INTERFACE,
        ClassKind::Enum => CompletionItemKind::ENUM,
    }
}

/// Compute the 0-based line number where a new `import` declaration should be inserted.
#[must_use]
pub fn import_insertion_line(sf: &ristretto_compiler::SourceFile, unit: &CompilationUnit) -> u32 {
    if let Some(last_imp) = unit.imports.last() {
        return sf.line_index().line_number(last_imp.span.range.end);
    }
    if let Some(pkg) = &unit.package {
        return sf.line_index().line_number(pkg.span.range.end);
    }
    0
}

fn import_insertion_edit(
    sf: &ristretto_compiler::SourceFile,
    unit: &CompilationUnit,
    encoding: PositionEncoding,
    fqn: &str,
) -> TextEdit {
    let anchor_end = unit
        .imports
        .last()
        .map(|imp| imp.span.range.end)
        .or_else(|| unit.package.as_ref().map(|pkg| pkg.span.range.end));
    if let Some(end) = anchor_end {
        let rest_of_line = sf
            .text
            .get(end as usize..)
            .and_then(|s| s.split('\n').next())
            .unwrap_or("");
        if !rest_of_line.trim().is_empty() {
            return TextEdit {
                range: text_range_to_lsp(
                    sf,
                    ristretto_compiler::TextRange::new(end, end),
                    encoding,
                ),
                new_text: format!("\nimport {fqn};"),
            };
        }
        let line = sf.line_index().line_number(end);
        return TextEdit {
            range: Range::new(Position::new(line, 0), Position::new(line, 0)),
            new_text: format!("import {fqn};\n"),
        };
    }
    TextEdit {
        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
        new_text: format!("import {fqn};\n"),
    }
}

fn java_keywords(version: SourceVersion) -> Vec<&'static str> {
    let mut kws = vec![
        "abstract",
        "assert",
        "boolean",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "class",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "false",
        "final",
        "finally",
        "float",
        "for",
        "if",
        "implements",
        "import",
        "instanceof",
        "int",
        "interface",
        "long",
        "native",
        "new",
        "null",
        "package",
        "private",
        "protected",
        "public",
        "return",
        "short",
        "static",
        "super",
        "switch",
        "synchronized",
        "this",
        "throw",
        "throws",
        "transient",
        "true",
        "try",
        "void",
        "volatile",
        "while",
    ];
    if version >= SourceVersion::Java10 {
        kws.push("var");
    }
    if version >= SourceVersion::Java14 {
        kws.push("yield");
    }
    if version >= SourceVersion::Java16 {
        kws.push("record");
    }
    if version >= SourceVersion::Java17 {
        kws.extend(["sealed", "non-sealed", "permits"]);
    }
    if version >= SourceVersion::Java21 {
        kws.push("when");
    }
    kws
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_completion_edge_cases_across_constructs() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/pkg/Other.java",
            "package pkg;\npublic class Other {\n    public static int VAL = 1;\n}\n",
        );
        ws.set_file(
            "/app/Main.java",
            "package app;\nimport pkg.Other;\npublic class Main {\n    int f;\n    static { int initLocal = 1; }\n    Main(int p) { int c = p; }\n    void a() {\n        int otherMethodLocal = 1;\n    }\n    void b() {\n        int[] arr = new int[1];\n        int _ = 0;\n        int x = arr.len;\n        int y = Other.;\n        \n    }\n    interface I { default void m() { int i = 1; } }\n    enum E { A; void e() { int v = 1; } }\n    @interface Ann {}\n    record R(int a) { R { int rc = a; } }\n}\n",
        );
        ws.set_file(
            "/Compact.java",
            "void main() {\n    int local = 1;\n    \n}\n",
        );
        ws.set_file("/module-info.java", "module demo {}\n");

        let analysis = ws.analysis();
        let main_id = analysis
            .file_id(std::path::Path::new("/app/Main.java"))
            .expect("main");
        let compact_id = analysis
            .file_id(std::path::Path::new("/Compact.java"))
            .expect("compact");
        let mod_id = analysis
            .file_id(std::path::Path::new("/module-info.java"))
            .expect("mod");

        // Dot completion on invalid FileId
        assert_eq!(
            dot_member_completions(&analysis, FileId(999), "x", ""),
            Vec::new()
        );

        // Dot completion on array (`arr.len`)
        let main_text = analysis.file(main_id).expect("sf").text.as_str();
        let arr_dot = main_text.find("arr.len").expect("arr.len") + 3;
        let arr_items = dot_member_completions(
            &analysis,
            main_id,
            main_text.get(..arr_dot).expect("arr prefix"),
            "len",
        );
        assert!(arr_items.iter().any(|i| i.label == "length"));

        // Dot completion fallback via resolve_type_by_name (`Other.`)
        let other_dot = main_text.find("Other.;").expect("Other.") + 5;
        let other_items = dot_member_completions(
            &analysis,
            main_id,
            main_text.get(..other_dot).expect("other prefix"),
            "",
        );
        assert!(other_items.iter().any(|i| i.label == "VAL"));

        // General completion inside method `b` (auto-import, local filtering, unnamed `_` skip)
        let _ = completions(
            &analysis,
            main_id,
            Position::new(14, 8),
            SourceVersion::Java25,
            PositionEncoding::Utf16,
        );

        // Completion inside Java 25 compact source file
        let _ = completions(
            &analysis,
            compact_id,
            Position::new(2, 4),
            SourceVersion::Java25,
            PositionEncoding::Utf16,
        );

        // collect_local_completions / find_enclosing_callable_range across all decl kinds
        let main_unit = analysis.unit(main_id).expect("unit");
        let mod_unit = analysis.unit(mod_id).expect("mod unit");
        assert!(find_enclosing_callable_range(mod_unit, 0).is_none());
        let mut seen = AHashSet::new();
        let mut items = Vec::new();
        collect_local_completions(
            &analysis,
            FileId(999),
            main_unit,
            0,
            "",
            &mut seen,
            &mut items,
        );
        for needle in [
            "int initLocal",
            "int c = p",
            "int i = 1",
            "int v = 1",
            "int rc = a",
        ] {
            let off = u32::try_from(main_text.find(needle).expect(needle)).expect("u32");
            let _ = find_enclosing_callable_range(main_unit, off);
        }

        // collect_enclosing_member_completions on nonexistent file
        collect_enclosing_member_completions(&analysis, FileId(999), 0, "", &mut seen, &mut items);

        // convert_compiler_completions covering all CompletionKind variants + 0-arg vs multi-arg methods
        let converted = convert_compiler_completions(
            vec![
                ristretto_compiler::CompletionItem {
                    label: "v".to_string(),
                    kind: CompletionKind::Variable,
                    detail: Some("int".to_string()),
                },
                ristretto_compiler::CompletionItem {
                    label: "f".to_string(),
                    kind: CompletionKind::Field,
                    detail: Some("int".to_string()),
                },
                ristretto_compiler::CompletionItem {
                    label: "m0".to_string(),
                    kind: CompletionKind::Method,
                    detail: Some("() -> void".to_string()),
                },
                ristretto_compiler::CompletionItem {
                    label: "m1".to_string(),
                    kind: CompletionKind::Method,
                    detail: Some("(int) -> void".to_string()),
                },
                ristretto_compiler::CompletionItem {
                    label: "C".to_string(),
                    kind: CompletionKind::Class,
                    detail: None,
                },
                ristretto_compiler::CompletionItem {
                    label: "if".to_string(),
                    kind: CompletionKind::Keyword,
                    detail: None,
                },
            ],
            "",
        );
        assert_eq!(converted.len(), 6);

        // resolve_type_by_name via import and same-package lookup
        assert!(resolve_type_by_name(&analysis, main_id, "Other").is_some());
        assert!(resolve_type_by_name(&analysis, main_id, "Main").is_some());
        assert!(resolve_type_by_name(&analysis, main_id, "DoesNotExist").is_none());
    }
}
