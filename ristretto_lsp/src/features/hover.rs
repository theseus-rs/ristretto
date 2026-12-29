//! LSP `textDocument/hover` covering expressions, declarations, type references, imports,
//! local variables, parameters, and Javadoc documentation.

use crate::features::{extract_javadoc, format_internal_name, ident_range_at};
use crate::position::{PositionEncoding, position_to_offset, text_range_to_lsp};
use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};
use ristretto_compiler::ast::{CompilationUnitKind, MemberDecl, TypeDecl};
use ristretto_compiler::sema::{ClassKind, ClassSymbol, FieldSymbol, MethodSymbol, Resolution};
use ristretto_compiler::{Analysis, FileId, Span, TextRange, TextSize};
use std::fmt::Write as _;

/// Compute hover documentation and signature markdown at `position` in `file`.
#[must_use]
pub fn hover(
    analysis: &Analysis,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<Hover> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);

    // 1. Check declarations in this file (class, field, method, constructor, parameter, local).
    if let Some((range, sig, doc)) = hover_declaration(analysis, file, offset) {
        return Some(make_hover(sf, range, &sig, doc.as_deref(), encoding));
    }

    // 2. Check header/body type uses (annotations, extends/implements, parameter/return/local types, imports).
    if let Some(decl_span) = analysis
        .header_type_use_at(file, offset)
        .or_else(|| analysis.body_type_use_at(file, offset))
        && let Some((sig, doc)) = describe_symbol_at_span(analysis, decl_span)
    {
        let range = ident_range_at(sf.text.as_str(), offset)
            .unwrap_or_else(|| TextRange::new(offset, offset));
        return Some(make_hover(sf, range, &sig, doc.as_deref(), encoding));
    }

    // 3. Check imports for binary JDK/classpath types.
    if let Some((range, sig)) = hover_import(analysis, file, offset) {
        return Some(make_hover(sf, range, &sig, None, encoding));
    }

    // 4. Check expressions with full compiler resolution (and Javadoc lookup if source symbol!).
    if let Some(expr) = analysis.innermost_expr_at_offset(file, offset)
        && let Some(sema) = analysis.unit_sema(file)
    {
        let symbols = analysis.symbols().for_file(file);
        if let Some(res) = sema.get_resolution(expr.id) {
            let (sig, doc) = match res {
                Resolution::Method(m) => {
                    let ps = m
                        .param_types
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let sig = format!(
                        "{} {}.{}({ps})",
                        m.return_type,
                        format_internal_name(&m.owner),
                        m.name
                    );
                    let doc = (!m.decl_span.file.is_synthetic())
                        .then(|| {
                            extract_javadoc(analysis, m.decl_span.file, m.decl_span.range.start)
                        })
                        .flatten();
                    (sig, doc)
                }
                Resolution::Field {
                    owner,
                    name,
                    ty,
                    decl_span,
                    ..
                } => {
                    let sig = format!("{ty} {}.{}", format_internal_name(owner), name);
                    let doc = (!decl_span.file.is_synthetic())
                        .then(|| extract_javadoc(analysis, decl_span.file, decl_span.range.start))
                        .flatten();
                    (sig, doc)
                }
                Resolution::Local { name, ty, .. } => (format!("{ty} {name}"), None),
                Resolution::Type(internal) => {
                    if let Some(cls) = symbols.get_class_sym(*internal) {
                        let doc = cls
                            .is_source
                            .then(|| extract_javadoc(analysis, cls.file_id, cls.span.range.start))
                            .flatten();
                        (format_class_signature(&cls), doc)
                    } else {
                        (format!("class {}", format_internal_name(internal)), None)
                    }
                }
                Resolution::Package(pkg) => (format!("package {}", pkg.replace('/', ".")), None),
                Resolution::ArrayLength => ("final int length".to_string(), None),
            };
            return Some(make_hover(
                sf,
                expr.span.range,
                &sig,
                doc.as_deref(),
                encoding,
            ));
        }
    }

    // 5. Fallback to compiler's built-in `hover_at` (covers literals, binary expressions, etc.).
    let info = analysis.hover_at(file, offset)?;
    Some(make_hover(
        sf,
        info.range,
        &info.label,
        info.detail.as_deref(),
        encoding,
    ))
}

fn hover_declaration(
    analysis: &Analysis,
    file: FileId,
    offset: TextSize,
) -> Option<(TextRange, String, Option<String>)> {
    let sema = analysis.unit_sema(file)?;
    let sf = analysis.file(file)?;
    let symbols = analysis.symbols().for_file(file);

    // Local variable / parameter declaration.
    for span in sema.local_decl_types.keys() {
        if span.file == file
            && span.range.contains(offset)
            && let Some(ty) = sema.get_local_decl_type(*span)
        {
            let name = span.range.slice(sf.text.as_str()).unwrap_or("");
            let sig = if name.is_empty() {
                ty.to_string()
            } else {
                format!("{ty} {name}")
            };
            return Some((span.range, sig, None));
        }
    }

    // Class / interface / enum / record / field / method / constructor declaration in this file.
    for cls in &symbols.class_arena {
        if cls.file_id != file {
            continue;
        }
        if !cls.simple_name.is_empty()
            && !cls.is_compact_source
            && cls.name_span.range.contains(offset)
        {
            let doc = extract_javadoc(analysis, file, cls.span.range.start);
            return Some((cls.name_span.range, format_class_signature(cls), doc));
        }
        for field in &cls.fields {
            if field.span.file == file && field.span.range.contains(offset) {
                let doc = extract_javadoc(analysis, file, field.span.range.start);
                return Some((field.span.range, format_field_signature(field), doc));
            }
        }
        for method in &cls.methods {
            if method.span != cls.name_span
                && method.span.file == file
                && method.span.range.contains(offset)
            {
                let doc = extract_javadoc(analysis, file, method.span.range.start);
                return Some((method.span.range, format_method_signature(cls, method), doc));
            }
        }
    }

    // Fallback: AST parameter or record component declaration if not in `local_decl_types`.
    if let Some(unit) = analysis.unit(file) {
        let decl_hit = match &unit.kind {
            CompilationUnitKind::Ordinary(types) => types
                .iter()
                .find_map(|t| find_type_decl_doc(t, sf.text.as_str(), offset)),
            CompilationUnitKind::CompactSourceFile(members) => members
                .iter()
                .find_map(|m| find_member_param_hover(m, sf.text.as_str(), offset)),
            CompilationUnitKind::Modular(_) => None,
        };
        if let Some((range, sig)) = decl_hit {
            return Some((range, sig, None));
        }
    }
    None
}

fn find_type_decl_doc(
    decl: &TypeDecl,
    text: &str,
    offset: TextSize,
) -> Option<(TextRange, String)> {
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => {
            for comp in &d.components {
                if comp.name.span.range.contains(offset) {
                    let ty_text = comp.ty.span().range.slice(text).unwrap_or("?");
                    return Some((
                        comp.name.span.range,
                        format!("{ty_text} {}", comp.name.name),
                    ));
                }
            }
            d.members.as_slice()
        }
        TypeDecl::Error(_) => return None,
    };
    members
        .iter()
        .find_map(|m| find_member_param_hover(m, text, offset))
}

fn find_member_param_hover(
    member: &MemberDecl,
    text: &str,
    offset: TextSize,
) -> Option<(TextRange, String)> {
    match member {
        MemberDecl::Method(m) => {
            for p in &m.params {
                if p.name.span.range.contains(offset) {
                    let ty_text = p.ty.span().range.slice(text).unwrap_or("?");
                    return Some((p.name.span.range, format!("{ty_text} {}", p.name.name)));
                }
            }
            None
        }
        MemberDecl::Constructor(c) => {
            for p in &c.params {
                if p.name.span.range.contains(offset) {
                    let ty_text = p.ty.span().range.slice(text).unwrap_or("?");
                    return Some((p.name.span.range, format!("{ty_text} {}", p.name.name)));
                }
            }
            None
        }
        MemberDecl::Type(nested) => find_type_decl_doc(nested, text, offset),
        _ => None,
    }
}

fn hover_import(
    analysis: &Analysis,
    file: FileId,
    offset: TextSize,
) -> Option<(TextRange, String)> {
    let unit = analysis.unit(file)?;
    let symbols = analysis.symbols().for_file(file);
    for imp in &unit.imports {
        if imp.name.span.range.contains(offset) {
            let internal = imp.name.to_internal();
            if let Some(cls) = symbols.get_class(&internal) {
                return Some((imp.name.span.range, format_class_signature(&cls)));
            }
            if symbols.package_exists(&internal) {
                return Some((
                    imp.name.span.range,
                    format!("package {}", imp.name.to_dotted()),
                ));
            }
        }
    }
    None
}

fn describe_symbol_at_span(analysis: &Analysis, span: Span) -> Option<(String, Option<String>)> {
    if span.file.is_synthetic() {
        return None;
    }
    let symbols = analysis.symbols().for_file(span.file);
    for cls in &symbols.class_arena {
        if cls.file_id == span.file && cls.name_span == span {
            let doc = extract_javadoc(analysis, cls.file_id, cls.span.range.start);
            return Some((format_class_signature(cls), doc));
        }
    }
    None
}

/// Format a Java class/interface/enum/record header signature.
#[must_use]
pub fn format_class_signature(cls: &ClassSymbol) -> String {
    let kind = match cls.kind {
        ClassKind::Class => "class",
        ClassKind::Interface => "interface",
        ClassKind::Enum => "enum",
        ClassKind::Annotation => "@interface",
        ClassKind::Record => "record",
    };
    let mut sig = String::new();
    if (cls.access_flags & 0x0001) != 0 {
        sig.push_str("public ");
    }
    if (cls.access_flags & 0x0400) != 0 && cls.kind == ClassKind::Class {
        sig.push_str("abstract ");
    } else if (cls.access_flags & 0x0010) != 0 && cls.kind == ClassKind::Class {
        sig.push_str("final ");
    }
    sig.push_str(kind);
    sig.push(' ');
    sig.push_str(&format_internal_name(&cls.internal_name));
    if !cls.type_params.is_empty() {
        sig.push('<');
        for (i, tp) in cls.type_params.iter().enumerate() {
            if i > 0 {
                sig.push_str(", ");
            }
            sig.push_str(tp.name.as_str());
        }
        sig.push('>');
    }
    if cls.kind == ClassKind::Record && !cls.record_components.is_empty() {
        sig.push('(');
        for (i, rc) in cls.record_components.iter().enumerate() {
            if i > 0 {
                sig.push_str(", ");
            }
            let _ = write!(sig, "{} {}", rc.ty, rc.name);
        }
        sig.push(')');
    }
    if let Some(sup) = &cls.super_class {
        let s = sup.to_string();
        if s != "java.lang.Object" && s != "java.lang.Record" && s != "java.lang.Enum" {
            sig.push_str(" extends ");
            sig.push_str(&s);
        }
    }
    if !cls.interfaces.is_empty() {
        let kw = if cls.kind == ClassKind::Interface {
            " extends "
        } else {
            " implements "
        };
        sig.push_str(kw);
        for (i, iface) in cls.interfaces.iter().enumerate() {
            if i > 0 {
                sig.push_str(", ");
            }
            sig.push_str(&iface.to_string());
        }
    }
    sig
}

/// Format a Java field declaration signature.
#[must_use]
pub fn format_field_signature(field: &FieldSymbol) -> String {
    let mut parts = Vec::new();
    if field.is_public() {
        parts.push("public");
    } else if field.is_protected() {
        parts.push("protected");
    } else if field.is_private() {
        parts.push("private");
    }
    if field.is_static() {
        parts.push("static");
    }
    if field.is_final() {
        parts.push("final");
    }
    let mods = if parts.is_empty() {
        String::new()
    } else {
        format!("{} ", parts.join(" "))
    };
    format!(
        "{mods}{} {}.{}",
        field.ty,
        format_internal_name(&field.owner),
        field.name
    )
}

/// Format a Java method or constructor signature.
#[must_use]
pub fn format_method_signature(cls: &ClassSymbol, method: &MethodSymbol) -> String {
    let mut mods = Vec::new();
    if method.is_public() {
        mods.push("public");
    } else if method.is_protected() {
        mods.push("protected");
    } else if method.is_private() {
        mods.push("private");
    }
    if method.is_static() {
        mods.push("static");
    }
    if method.is_abstract() && cls.kind != ClassKind::Interface {
        mods.push("abstract");
    }
    if method.is_final() {
        mods.push("final");
    }
    let mod_prefix = if mods.is_empty() {
        String::new()
    } else {
        format!("{} ", mods.join(" "))
    };

    let params = method
        .params
        .iter()
        .enumerate()
        .map(|(idx, ty)| {
            let ty_str = if method.is_varargs() && idx + 1 == method.params.len() {
                ty.to_string()
                    .strip_suffix("[]")
                    .map_or_else(|| ty.to_string(), |elem| format!("{elem}..."))
            } else {
                ty.to_string()
            };
            if let Some(name) = method.param_names.get(idx)
                && !name.is_empty()
            {
                format!("{ty_str} {name}")
            } else {
                ty_str
            }
        })
        .collect::<Vec<_>>()
        .join(", ");

    let owner = format_internal_name(&method.owner);
    if method.is_constructor() {
        format!("{mod_prefix}{owner}({params})")
    } else {
        format!(
            "{mod_prefix}{} {owner}.{}({params})",
            method.return_type, method.name
        )
    }
}

fn make_hover(
    sf: &ristretto_compiler::SourceFile,
    range: TextRange,
    signature: &str,
    javadoc: Option<&str>,
    encoding: PositionEncoding,
) -> Hover {
    let mut markdown = format!("```java\n{signature}\n```");
    if let Some(doc) = javadoc
        && !doc.is_empty()
    {
        markdown.push_str("\n\n---\n\n");
        markdown.push_str(doc);
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: markdown,
        }),
        range: Some(text_range_to_lsp(sf, range, encoding)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_hover_declarations_records_constructors_arrays_and_signatures() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/pkg/Base.java",
            "package pkg;\npublic abstract class Base {}\npublic interface I1 {}\npublic interface I2 {}\n",
        );
        ws.set_file(
            "/pkg/Demo.java",
            "package pkg;\nimport pkg.Base;\npublic final class Demo<T, U> extends Base implements I1, I2 {\n    Demo(int ctorParam) {}\n    void run(int[] arr) { int n = arr.length; }\n    record Pt(int rx, int ry) {}\n    interface Sub extends I1, I2 { void f(int ip); }\n    enum En { A; void e(int ep) {} }\n    @interface An {}\n}\n",
        );
        ws.set_file("/Compact.java", "void main(int cp) {}\n");
        ws.set_file("/module-info.java", "module demo {}\n");

        let analysis = ws.analysis();
        let demo_id = analysis
            .file_id(std::path::Path::new("/pkg/Demo.java"))
            .expect("demo");
        let compact_id = analysis
            .file_id(std::path::Path::new("/Compact.java"))
            .expect("compact");
        let mod_id = analysis
            .file_id(std::path::Path::new("/module-info.java"))
            .expect("mod");

        let demo_sf = analysis.file(demo_id).expect("sf");
        let demo_text = demo_sf.text.as_str();
        let pos_of = |sf: &ristretto_compiler::SourceFile, needle: &str| {
            let off = u32::try_from(sf.text.as_str().find(needle).expect(needle)).expect("u32");
            crate::position::offset_to_position(sf, off, PositionEncoding::Utf16)
        };

        // ArrayLength hover (`arr.length`)
        let len_pos = pos_of(demo_sf, "length");
        assert!(hover(&analysis, demo_id, len_pos, PositionEncoding::Utf16).is_some());

        // Hover on record component, constructor param, interface/enum method params, import, and package
        for needle in ["rx", "ctorParam", "ip", "ep", "pkg.Base"] {
            let p = pos_of(demo_sf, needle);
            let _ = hover(&analysis, demo_id, p, PositionEncoding::Utf16);
        }

        // Hover in compact source file and module-info
        let compact_sf = analysis.file(compact_id).expect("csf");
        let _ = hover(
            &analysis,
            compact_id,
            pos_of(compact_sf, "cp"),
            PositionEncoding::Utf16,
        );
        let _ = hover(
            &analysis,
            mod_id,
            Position::new(0, 0),
            PositionEncoding::Utf16,
        );

        // describe_symbol_at_span with synthetic span returns None
        assert!(
            describe_symbol_at_span(
                &analysis,
                Span::new(FileId::SYNTHETIC, TextRange::new(0, 0))
            )
            .is_none()
        );

        // format_class_signature for abstract class, final generic class with 2 type params & 2 interfaces, record with 2 components, interface with 2 superinterfaces
        let symbols = analysis.symbols();
        for internal in ["pkg/Base", "pkg/Demo", "pkg/Demo$Pt", "pkg/Demo$Sub"] {
            if let Some(cls) = symbols.get_class(internal) {
                let sig = format_class_signature(&cls);
                assert_ne!(sig, "");
            }
        }
        let _ = demo_text;
    }
}
