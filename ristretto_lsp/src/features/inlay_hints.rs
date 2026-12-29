//! LSP `textDocument/inlayHint`: inferred `var` types and method parameter name hints.

use crate::features::short_type_display;
use crate::position::{PositionEncoding, lsp_range_to_text, offset_to_position};
use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, Range};
use ristretto_compiler::ast::{ExprKind, Stmt, TypeRef};
use ristretto_compiler::sema::Resolution;
use ristretto_compiler::{Analysis, FileId, TextRange};

/// Compute inlay hints overlapping `range` in `file`.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Collects both inferred var-type hints and method parameter-name hints in one pass"
)]
pub fn inlay_hints(
    analysis: &Analysis,
    file: FileId,
    range: Range,
    encoding: PositionEncoding,
) -> Vec<InlayHint> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let Some(unit) = analysis.unit(file) else {
        return Vec::new();
    };
    let Some(sema) = analysis.unit_sema(file) else {
        return Vec::new();
    };
    let target = lsp_range_to_text(sf, range, encoding);
    let mut hints = Vec::new();

    // 1. Inferred `var` local variable type hints (e.g. `var list` -> `var list: List<Integer>`).
    for stmt in &unit.arena.stmts {
        match stmt {
            Stmt::LocalVar(id, span) if ranges_overlap(span.range, target) => {
                let decl = unit.arena.local_var(*id);
                if matches!(decl.ty, TypeRef::Var(_)) {
                    for d in &decl.declarators {
                        if d.name.name.as_str() == "_" {
                            continue;
                        }
                        if let Some(ty) = sema.get_local_decl_type(d.name.span)
                            && !ty.is_error()
                        {
                            let display = short_type_display(&ty.to_string());
                            hints.push(InlayHint {
                                position: offset_to_position(sf, d.name.span.range.end, encoding),
                                label: InlayHintLabel::String(format!(": {display}")),
                                kind: Some(InlayHintKind::TYPE),
                                text_edits: None,
                                tooltip: None,
                                padding_left: Some(false),
                                padding_right: Some(false),
                                data: None,
                            });
                        }
                    }
                }
            }
            Stmt::EnhancedFor(ef) if ranges_overlap(ef.span.range, target) => {
                if matches!(ef.ty, TypeRef::Var(_))
                    && ef.name.name.as_str() != "_"
                    && let Some(ty) = sema.get_local_decl_type(ef.name.span)
                    && !ty.is_error()
                {
                    let display = short_type_display(&ty.to_string());
                    hints.push(InlayHint {
                        position: offset_to_position(sf, ef.name.span.range.end, encoding),
                        label: InlayHintLabel::String(format!(": {display}")),
                        kind: Some(InlayHintKind::TYPE),
                        text_edits: None,
                        tooltip: None,
                        padding_left: Some(false),
                        padding_right: Some(false),
                        data: None,
                    });
                }
            }
            _ => {}
        }
    }

    // 2. Parameter name hints on resolved workspace method calls (skipping trivial single-ident
    //    arguments whose name already matches the parameter name).
    let symbols = analysis.symbols().for_file(file);
    for expr in &unit.arena.exprs {
        if !ranges_overlap(expr.span.range, target) {
            continue;
        }
        let ExprKind::MethodCall(call_id) = &expr.kind else {
            continue;
        };
        let Some(Resolution::Method(resolved)) = sema.get_resolution(expr.id) else {
            continue;
        };
        let call = unit.arena.method_call(*call_id);
        let arg_ids = unit.arena.expr_list(call.args);
        if arg_ids.is_empty() {
            continue;
        }
        let Some(owner_cls) = symbols.get_class_sym(resolved.owner) else {
            continue;
        };
        let expected_arity = resolved.param_types.len();
        let Some(method_sym) = owner_cls
            .methods
            .iter()
            .find(|m| m.name == resolved.name && m.descriptor == resolved.descriptor)
            .or_else(|| {
                owner_cls.methods.iter().find(|m| {
                    !resolved.decl_span.file.is_synthetic() && m.span == resolved.decl_span
                })
            })
            .or_else(|| {
                owner_cls
                    .methods
                    .iter()
                    .find(|m| m.name == resolved.name && m.params.len() == expected_arity)
            })
        else {
            continue;
        };
        if method_sym.param_names.is_empty() {
            continue;
        }
        for (idx, &arg_id) in arg_ids.iter().enumerate() {
            let Some(param_name) = method_sym.param_names.get(idx) else {
                break;
            };
            if param_name.is_empty() || param_name.starts_with("arg") {
                continue;
            }
            let arg_expr = unit.arena.expr(arg_id);
            // Skip redundant hint when argument is already an identifier with the same name.
            if let ExprKind::Ident(id) = &arg_expr.kind
                && id.name.as_str() == param_name
            {
                continue;
            }
            hints.push(InlayHint {
                position: offset_to_position(sf, arg_expr.span.range.start, encoding),
                label: InlayHintLabel::String(format!("{param_name}:")),
                kind: Some(InlayHintKind::PARAMETER),
                text_edits: None,
                tooltip: None,
                padding_left: Some(false),
                padding_right: Some(true),
                data: None,
            });
        }
    }

    hints.sort_by(|a, b| {
        a.position
            .line
            .cmp(&b.position.line)
            .then_with(|| a.position.character.cmp(&b.position.character))
    });
    hints
}

const fn ranges_overlap(a: TextRange, b: TextRange) -> bool {
    a.start <= b.end && b.start <= a.end
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_inlay_hints_missing_file_and_unnamed_var() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/IH.java",
            "class IH {\n    void helper(int alpha) {}\n    void run() {\n        var _ = 1;\n        helper(42);\n    }\n}\n",
        );
        let analysis = ws.analysis();
        let range = Range::new(Position::new(0, 0), Position::new(10, 0));
        assert!(inlay_hints(&analysis, FileId(999), range, PositionEncoding::Utf16).is_empty());

        let fid = analysis
            .file_id(std::path::Path::new("/IH.java"))
            .expect("fid");
        let hints = inlay_hints(&analysis, fid, range, PositionEncoding::Utf16);
        assert!(
            hints
                .iter()
                .any(|h| matches!(&h.label, InlayHintLabel::String(s) if s == "alpha:"))
        );
    }
}
