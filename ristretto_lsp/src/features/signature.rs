//! LSP `textDocument/signatureHelp` for method calls and constructor invocations.

use crate::position::{PositionEncoding, position_to_offset};
use lsp_types::{
    ParameterInformation, ParameterLabel, Position, SignatureHelp, SignatureInformation,
};
use ristretto_compiler::sema::Resolution;
use ristretto_compiler::types::Type;
use ristretto_compiler::{Analysis, FileId};

/// Compute [`SignatureHelp`] when the cursor is inside a method or constructor argument list.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Resolves constructor, qualified, unqualified, and fallback signature overloads"
)]
pub fn signature_help(
    analysis: &Analysis,
    file: FileId,
    position: Position,
    encoding: PositionEncoding,
) -> Option<SignatureHelp> {
    let sf = analysis.file(file)?;
    let offset = position_to_offset(sf, position, encoding);
    let text = sf.text.as_str();
    let (open_paren, active_param) = find_enclosing_call_paren(text, offset as usize)?;

    // Inspect the identifier immediately preceding `(` (stripping generic arguments like `<>` or `<String>`
    // for constructor invocations such as `new ArrayList<>(|)`).
    let before_paren = strip_trailing_type_args(text.get(..open_paren)?.trim_end());
    let ident_start = before_paren
        .char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .map_or(0, |(idx, c)| idx + c.len_utf8());
    let callee_name = before_paren.get(ident_start..)?;
    if callee_name.is_empty() {
        return None;
    }

    let before_callee = before_paren.get(..ident_start).unwrap_or("").trim_end();
    let symbols = analysis.symbols().for_file(file);
    let sema = analysis.unit_sema(file)?;

    // Determine candidate methods/constructors.
    let mut signatures: Vec<SignatureInformation> = Vec::new();
    let mut active_signature: u32 = 0;

    // Case A: constructor invocation (`new Type(...)`).
    if before_callee.ends_with("new")
        && before_callee.strip_suffix("new").is_none_or(|prefix| {
            prefix.is_empty() || !prefix.ends_with(|c: char| c.is_alphanumeric() || c == '_')
        })
    {
        if let Some(cls) = resolve_simple_or_qualified_class(analysis, file, callee_name) {
            for m in &cls.methods {
                if m.is_constructor() && !m.is_bridge_or_synthetic() {
                    signatures.push(build_signature_info(
                        callee_name,
                        None,
                        &m.params,
                        &m.param_names,
                        m.is_varargs(),
                    ));
                }
            }
        }
    } else if let Some(before_dot) = before_callee.strip_suffix('.') {
        // Case B: qualified method call `receiver.method(...)`.
        let probe = u32::try_from(before_dot.trim_end().len().saturating_sub(1)).unwrap_or(0);
        if let Some(recv_expr) = analysis.innermost_expr_at_offset(file, probe)
            && let Type::Class(ct) = sema.get_type(recv_expr.id)
        {
            let is_static_only =
                matches!(sema.get_resolution(recv_expr.id), Some(Resolution::Type(_)));
            let candidates = symbols.collect_methods(ct, callee_name);
            for cand in candidates {
                let m = &cand.symbol;
                if (is_static_only && !m.is_static()) || m.is_bridge_or_synthetic() {
                    continue;
                }
                signatures.push(build_signature_info(
                    callee_name,
                    Some(&cand.subst_return),
                    &cand.subst_params,
                    &m.param_names,
                    m.is_varargs(),
                ));
            }
        }
    } else {
        // Case C: unqualified method call inside the enclosing class.
        let probe = u32::try_from(open_paren).unwrap_or(0);
        if let Some(enclosing) = analysis.enclosing_class_at(file, probe)
            && let Some(cls) = symbols.get_class(&enclosing)
        {
            let ct = ristretto_compiler::sema::env::default_class_type_with_owner(symbols, &cls);
            for cand in symbols.collect_methods(&ct, callee_name) {
                if cand.symbol.is_bridge_or_synthetic() {
                    continue;
                }
                signatures.push(build_signature_info(
                    callee_name,
                    Some(&cand.subst_return),
                    &cand.subst_params,
                    &cand.symbol.param_names,
                    cand.symbol.is_varargs(),
                ));
            }
        }
    }

    // Fallback: if the call already resolved in `UnitSema`, surface that signature directly.
    if signatures.is_empty()
        && let Some(expr) =
            analysis.innermost_expr_at_offset(file, u32::try_from(ident_start).unwrap_or(0))
        && let Some(Resolution::Method(m)) = sema.get_resolution(expr.id)
    {
        signatures.push(build_signature_info(
            &m.name,
            Some(&m.return_type),
            &m.param_types,
            &[],
            false,
        ));
    }

    if signatures.is_empty() {
        return None;
    }

    // Prefer an overload with parameter count > active_param (or matching resolved call).
    if let Some((idx, _)) = signatures.iter().enumerate().find(|(_, sig)| {
        sig.parameters
            .as_ref()
            .is_some_and(|ps| ps.len() > active_param as usize)
    }) {
        active_signature = u32::try_from(idx).unwrap_or(0);
    }

    Some(SignatureHelp {
        signatures,
        active_signature: Some(active_signature),
        active_parameter: Some(active_param),
    })
}

fn build_signature_info(
    name: &str,
    return_type: Option<&Type>,
    params: &[Type],
    param_names: &[String],
    is_varargs: bool,
) -> SignatureInformation {
    let mut label = String::new();
    if let Some(ret) = return_type {
        label.push_str(&ret.to_string());
        label.push(' ');
    }
    label.push_str(name);
    label.push('(');

    let mut param_infos = Vec::with_capacity(params.len());
    for (idx, ty) in params.iter().enumerate() {
        if idx > 0 {
            label.push_str(", ");
        }
        let ty_str = if is_varargs && idx + 1 == params.len() {
            ty.to_string()
                .strip_suffix("[]")
                .map_or_else(|| ty.to_string(), |elem| format!("{elem}..."))
        } else {
            ty.to_string()
        };
        let p_label = if let Some(pname) = param_names.get(idx)
            && !pname.is_empty()
        {
            format!("{ty_str} {pname}")
        } else {
            ty_str
        };
        label.push_str(&p_label);
        param_infos.push(ParameterInformation {
            label: ParameterLabel::Simple(p_label),
            documentation: None,
        });
    }
    label.push(')');

    SignatureInformation {
        label,
        documentation: None,
        parameters: Some(param_infos),
        active_parameter: None,
    }
}

fn strip_trailing_type_args(before_paren: &str) -> &str {
    if !before_paren.ends_with('>') {
        return before_paren;
    }
    let bytes = before_paren.as_bytes();
    let mut depth: usize = 0;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes.get(i).copied() {
            Some(b'>') => depth += 1,
            Some(b'<') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return before_paren.get(..i).unwrap_or(before_paren).trim_end();
                }
            }
            Some(b';' | b'{' | b'}' | b'(' | b')') => break,
            _ => {}
        }
    }
    before_paren
}

#[expect(
    clippy::too_many_lines,
    reason = "Scans Java strings, text blocks, chars, comments, and balanced brackets in one pass"
)]
fn find_enclosing_call_paren(text: &str, cursor: usize) -> Option<(usize, u32)> {
    let bytes = text.as_bytes();
    let limit = cursor.min(bytes.len());
    let mut depth_bracket: i32 = 0;
    let mut depth_brace: i32 = 0;
    let mut in_string = false;
    let mut in_text_block = false;
    let mut in_char = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    // Scan forward up to `limit` tracking open paren stack while ignoring comments, strings, chars, and text blocks.
    let mut stack: Vec<(usize, u32, i32, i32)> = Vec::new();
    let mut i = 0usize;
    while i < limit {
        let b = bytes.get(i).copied().unwrap_or(0);
        let next = bytes.get(i + 1).copied();
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_text_block {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' && next == Some(b'"') && bytes.get(i + 2).copied() == Some(b'"') {
                in_text_block = false;
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && next == Some(b'/') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' && next == Some(b'"') && bytes.get(i + 2).copied() == Some(b'"') {
            in_text_block = true;
            i += 3;
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'\'' => in_char = true,
            b'(' => stack.push((i, 0, depth_bracket, depth_brace)),
            b')' => {
                stack.pop();
            }
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = (depth_bracket - 1).max(0),
            b'{' => depth_brace += 1,
            b'}' => depth_brace = (depth_brace - 1).max(0),
            b',' => {
                if let Some(top) = stack.last_mut()
                    && depth_bracket == top.2
                    && depth_brace == top.3
                {
                    top.1 = top.1.saturating_add(1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    stack.pop().map(|(offset, commas, _, _)| (offset, commas))
}

fn resolve_simple_or_qualified_class(
    analysis: &Analysis,
    file: FileId,
    name: &str,
) -> Option<std::sync::Arc<ristretto_compiler::sema::ClassSymbol>> {
    let symbols = analysis.symbols().for_file(file);
    let internal = name.replace('.', "/");
    if let Some(c) = symbols.get_class(&internal) {
        return Some(c);
    }
    if let Some(c) = symbols.get_class(&format!("java/lang/{name}")) {
        return Some(c);
    }
    if let Some(unit) = analysis.unit(file) {
        for imp in &unit.imports {
            if imp
                .name
                .parts
                .last()
                .is_some_and(|p| p.name.as_str() == name)
                && let Some(c) = symbols.get_class(&imp.name.to_internal())
            {
                return Some(c);
            }
        }
        if let Some(pkg) = &unit.package {
            let candidate = format!("{}/{name}", pkg.name.to_internal());
            if let Some(c) = symbols.get_class(&candidate) {
                return Some(c);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_signature_varargs_and_same_package_resolution() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/pkg/Helper.java",
            "package pkg;\npublic class Helper {\n    public Helper(int a, int... rest) {}\n}\n",
        );
        ws.set_file(
            "/pkg/Caller.java",
            "package pkg;\npublic class Caller {\n    void call(int a, int... more) {}\n    void run() {\n        call(1, 2);\n        new Helper(1, 2);\n    }\n}\n",
        );
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/pkg/Caller.java"))
            .expect("fid");
        let sf = analysis.file(fid).expect("sf");
        let call_off =
            u32::try_from(sf.text.as_str().find("call(1, 2)").expect("call") + 6).expect("u32");
        let pos = crate::position::offset_to_position(sf, call_off, PositionEncoding::Utf16);
        let sig = signature_help(&analysis, fid, pos, PositionEncoding::Utf16);
        assert!(sig.is_some());
        assert!(resolve_simple_or_qualified_class(&analysis, fid, "Helper").is_some());
        assert!(resolve_simple_or_qualified_class(&analysis, fid, "Missing").is_none());
    }
}
