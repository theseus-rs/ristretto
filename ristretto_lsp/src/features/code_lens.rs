//! LSP `textDocument/codeLens`: runnable `main` entry points and symbol reference counts.

use crate::position::{PositionEncoding, text_range_to_lsp};
use lsp_types::{CodeLens, Command, Uri};
use ristretto_compiler::ast::{
    CompilationUnitKind, MemberDecl, MethodDecl, ModifierFlags, Param, TypeDecl, TypeRef,
};
use ristretto_compiler::{Analysis, FileId, SourceVersion};

/// Compute [`CodeLens`] entries for `file`:
/// - `▶ Run` above executable `main(...)` methods (classic & Java 25 compact source `void main()`)
/// - Reference count lenses above declared classes/interfaces/enums/records and methods.
#[must_use]
pub fn code_lenses(
    analysis: &Analysis,
    file: FileId,
    uri: &Uri,
    source_version: SourceVersion,
    encoding: PositionEncoding,
) -> Vec<CodeLens> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let Some(unit) = analysis.unit(file) else {
        return Vec::new();
    };

    let mut lenses = Vec::new();
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                collect_type_lenses(
                    analysis,
                    sf,
                    file,
                    uri,
                    decl,
                    source_version,
                    encoding,
                    &mut lenses,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            for member in members {
                collect_member_lenses(
                    analysis,
                    sf,
                    file,
                    uri,
                    member,
                    true,
                    source_version,
                    encoding,
                    &mut lenses,
                );
            }
        }
        CompilationUnitKind::Modular(_) => {}
    }
    lenses
}

#[expect(
    clippy::too_many_arguments,
    reason = "Walks AST type declarations to emit Run and reference-count CodeLenses"
)]
fn collect_type_lenses(
    analysis: &Analysis,
    sf: &ristretto_compiler::SourceFile,
    file: FileId,
    uri: &Uri,
    decl: &TypeDecl,
    source_version: SourceVersion,
    encoding: PositionEncoding,
    out: &mut Vec<CodeLens>,
) {
    let Some(name) = decl.name() else {
        return;
    };
    let range = text_range_to_lsp(sf, name.span.range, encoding);
    let ref_count = analysis
        .references(file, name.span.range.start)
        .len()
        .saturating_sub(1);
    out.push(CodeLens {
        range,
        command: Some(Command {
            title: format_ref_count(ref_count),
            command: "ristretto.showReferences".to_string(),
            arguments: Some(vec![
                serde_json::json!(uri.as_str()),
                serde_json::json!(range.start),
            ]),
        }),
        data: None,
    });

    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return,
    };
    for member in members {
        collect_member_lenses(
            analysis,
            sf,
            file,
            uri,
            member,
            false,
            source_version,
            encoding,
            out,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Walks AST member declarations to emit Run and reference-count CodeLenses"
)]
fn collect_member_lenses(
    analysis: &Analysis,
    sf: &ristretto_compiler::SourceFile,
    file: FileId,
    uri: &Uri,
    member: &MemberDecl,
    compact_source: bool,
    source_version: SourceVersion,
    encoding: PositionEncoding,
    out: &mut Vec<CodeLens>,
) {
    match member {
        MemberDecl::Method(m) => {
            let range = text_range_to_lsp(sf, m.name.span.range, encoding);
            if is_runnable_main(m, compact_source, source_version) {
                out.push(CodeLens {
                    range,
                    command: Some(Command {
                        title: "▶ Run".to_string(),
                        command: "ristretto.run".to_string(),
                        arguments: Some(vec![serde_json::json!(uri.as_str())]),
                    }),
                    data: None,
                });
            }
            let ref_count = analysis
                .references(file, m.name.span.range.start)
                .len()
                .saturating_sub(1);
            out.push(CodeLens {
                range,
                command: Some(Command {
                    title: format_ref_count(ref_count),
                    command: "ristretto.showReferences".to_string(),
                    arguments: Some(vec![
                        serde_json::json!(uri.as_str()),
                        serde_json::json!(range.start),
                    ]),
                }),
                data: None,
            });
        }
        MemberDecl::Type(nested) => {
            collect_type_lenses(
                analysis,
                sf,
                file,
                uri,
                nested,
                source_version,
                encoding,
                out,
            );
        }
        _ => {}
    }
}

fn is_runnable_main(m: &MethodDecl, compact_source: bool, source_version: SourceVersion) -> bool {
    if m.name.name.as_str() != "main"
        || !matches!(m.return_type, TypeRef::Void(_))
        || !(compact_source || m.body.is_some())
        || m.modifiers.flags.contains(ModifierFlags::PRIVATE)
    {
        return false;
    }
    let has_string_args =
        m.params.len() == 1 && m.params.first().is_some_and(is_string_array_param);
    if compact_source || source_version >= SourceVersion::Java25 {
        m.params.is_empty() || has_string_args
    } else {
        m.modifiers.flags.contains(ModifierFlags::PUBLIC)
            && m.modifiers.flags.contains(ModifierFlags::STATIC)
            && has_string_args
    }
}

fn is_string_array_param(param: &Param) -> bool {
    if param.is_varargs || param.extra_dims == 1 {
        return is_string_type_ref(&param.ty);
    }
    if param.extra_dims == 0
        && let TypeRef::Array { element, .. } = &param.ty
    {
        return is_string_type_ref(element);
    }
    false
}

fn is_string_type_ref(ty: &TypeRef) -> bool {
    let TypeRef::Named { segments, .. } = ty else {
        return false;
    };
    let names: Vec<&str> = segments.iter().map(|s| s.name.name.as_str()).collect();
    names.as_slice() == ["String"] || names.as_slice() == ["java", "lang", "String"]
}

fn format_ref_count(count: usize) -> String {
    if count == 1 {
        "1 reference".to_string()
    } else {
        format!("{count} references")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::str::FromStr;
    use std::sync::Arc;

    #[test]
    fn code_lenses_handles_missing_file_and_all_type_kinds() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/Kinds.java",
            "interface I { void a(); }\nenum E { A }\n@interface Ann { int v() default 1; }\nrecord R(int x) {}\n",
        );
        ws.set_file("/module-info.java", "module demo {}\n");
        let analysis = ws.analysis();
        let uri = Uri::from_str("file:///Kinds.java").expect("uri");
        assert_eq!(
            code_lenses(
                &analysis,
                FileId(999),
                &uri,
                SourceVersion::Java25,
                PositionEncoding::Utf16
            ),
            Vec::new()
        );

        let fid = analysis
            .file_id(std::path::Path::new("/Kinds.java"))
            .expect("fid");
        assert_ne!(
            code_lenses(
                &analysis,
                fid,
                &uri,
                SourceVersion::Java25,
                PositionEncoding::Utf16
            ),
            Vec::new()
        );

        let mfid = analysis
            .file_id(std::path::Path::new("/module-info.java"))
            .expect("mfid");
        let muri = Uri::from_str("file:///module-info.java").expect("muri");
        assert_eq!(
            code_lenses(
                &analysis,
                mfid,
                &muri,
                SourceVersion::Java25,
                PositionEncoding::Utf16
            ),
            Vec::new()
        );
    }
}
