//! LSP `textDocument/semanticTokens/full` delta encoding.

use crate::position::{PositionEncoding, offset_to_position};
use lsp_types::{
    SemanticToken as LspSemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokens,
    SemanticTokensLegend, SemanticTokensResult,
};
use ristretto_compiler::{Analysis, FileId, SemanticTokenKind};

/// Ordered semantic token types advertised in [`lsp_types::ServerCapabilities`].
pub const TOKEN_TYPES: &[SemanticTokenType] = &[
    SemanticTokenType::KEYWORD,  // 0
    SemanticTokenType::TYPE,     // 1
    SemanticTokenType::METHOD,   // 2
    SemanticTokenType::PROPERTY, // 3
    SemanticTokenType::VARIABLE, // 4
    SemanticTokenType::STRING,   // 5
    SemanticTokenType::NUMBER,   // 6
    SemanticTokenType::COMMENT,  // 7
    SemanticTokenType::OPERATOR, // 8
];

/// Semantic token modifiers advertised in [`lsp_types::ServerCapabilities`].
pub const TOKEN_MODIFIERS: &[SemanticTokenModifier] = &[
    SemanticTokenModifier::DECLARATION,
    SemanticTokenModifier::STATIC,
    SemanticTokenModifier::READONLY,
    SemanticTokenModifier::DEPRECATED,
];

/// Return the [`SemanticTokensLegend`] advertised during LSP `initialize`.
#[must_use]
pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: TOKEN_TYPES.to_vec(),
        token_modifiers: TOKEN_MODIFIERS.to_vec(),
    }
}

/// Encode all semantic tokens for `file` into LSP delta-encoded [`SemanticTokensResult`].
///
/// Multi-line tokens (such as block comments or text blocks) are split per line as required by
/// the LSP 3.17 specification (when `multilineTokenSupport` is false).
#[must_use]
pub fn semantic_tokens_full(
    analysis: &Analysis,
    file: FileId,
    encoding: PositionEncoding,
) -> SemanticTokensResult {
    let Some(sf) = analysis.file(file) else {
        return SemanticTokensResult::Tokens(SemanticTokens::default());
    };
    let text = sf.text.as_str();
    let tokens = analysis.semantic_tokens(file);

    let mut data: Vec<LspSemanticToken> = Vec::with_capacity(tokens.len());
    let mut prev_line: u32 = 0;
    let mut prev_start: u32 = 0;

    for tok in tokens {
        let token_type = kind_to_index(tok.kind);
        let start_pos = offset_to_position(sf, tok.range.start, encoding);
        let end_pos = offset_to_position(sf, tok.range.end, encoding);

        if start_pos.line == end_pos.line {
            let length = end_pos.character.saturating_sub(start_pos.character);
            if length == 0 {
                continue;
            }
            push_token(
                &mut data,
                &mut prev_line,
                &mut prev_start,
                start_pos.line,
                start_pos.character,
                length,
                token_type,
                0,
            );
        } else {
            // Split multi-line tokens cleanly across each line.
            for line in start_pos.line..=end_pos.line {
                let Some(line_range) = sf.line_index().line_range(text, line + 1) else {
                    continue;
                };
                let seg_start = if line == start_pos.line {
                    start_pos.character
                } else {
                    0
                };
                let seg_end = if line == end_pos.line {
                    end_pos.character
                } else {
                    offset_to_position(sf, line_range.end, encoding).character
                };
                let length = seg_end.saturating_sub(seg_start);
                if length == 0 {
                    continue;
                }
                push_token(
                    &mut data,
                    &mut prev_line,
                    &mut prev_start,
                    line,
                    seg_start,
                    length,
                    token_type,
                    0,
                );
            }
        }
    }

    SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Encodes a single LSP delta semantic token tuple"
)]
fn push_token(
    out: &mut Vec<LspSemanticToken>,
    prev_line: &mut u32,
    prev_start: &mut u32,
    line: u32,
    start: u32,
    length: u32,
    token_type: u32,
    token_modifiers_bitset: u32,
) {
    if line < *prev_line || (line == *prev_line && start < *prev_start) {
        return;
    }
    let delta_line = line - *prev_line;
    let delta_start = if delta_line == 0 {
        start - *prev_start
    } else {
        start
    };
    out.push(LspSemanticToken {
        delta_line,
        delta_start,
        length,
        token_type,
        token_modifiers_bitset,
    });
    *prev_line = line;
    *prev_start = start;
}

const fn kind_to_index(kind: SemanticTokenKind) -> u32 {
    match kind {
        SemanticTokenKind::Keyword => 0,
        SemanticTokenKind::Type => 1,
        SemanticTokenKind::Method => 2,
        SemanticTokenKind::Property => 3,
        SemanticTokenKind::Variable => 4,
        SemanticTokenKind::String => 5,
        SemanticTokenKind::Number => 6,
        SemanticTokenKind::Comment => 7,
        SemanticTokenKind::Operator => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn covers_semantic_tokens_multiline_empty_line_out_of_order_and_operator() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/S.java",
            "/* line1\n\nline3 */\nclass S { int x = 1 + 2; }\n",
        );
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/S.java"))
            .expect("fid");

        let _ = semantic_tokens_full(&analysis, FileId(999), PositionEncoding::Utf16);
        let _ = semantic_tokens_full(&analysis, fid, PositionEncoding::Utf16);

        let mut out = Vec::new();
        let mut prev_line = 2;
        let mut prev_start = 5;
        push_token(&mut out, &mut prev_line, &mut prev_start, 1, 0, 3, 0, 0);
        push_token(&mut out, &mut prev_line, &mut prev_start, 2, 2, 3, 0, 0);
        assert_eq!(out, Vec::new());
        assert_eq!(kind_to_index(SemanticTokenKind::Operator), 8);
    }
}
