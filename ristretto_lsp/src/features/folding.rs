//! LSP `textDocument/foldingRange` for imports, types, methods, blocks, comments, and text blocks.

use lsp_types::{FoldingRange, FoldingRangeKind};
use ristretto_compiler::lexer::{TokenKind, TriviaKind};
use ristretto_compiler::{Analysis, FileId};

/// Compute folding ranges for `file`.
#[must_use]
pub fn folding_ranges(analysis: &Analysis, file: FileId) -> Vec<FoldingRange> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    let line_index = sf.line_index();
    let mut ranges = Vec::new();

    // 1. Fold contiguous import blocks (`import ...;`).
    if let Some(unit) = analysis.unit(file)
        && unit.imports.len() >= 2
        && let (Some(first), Some(last)) = (unit.imports.first(), unit.imports.last())
    {
        let start_line = line_index
            .line_number(first.span.range.start)
            .saturating_sub(1);
        let end_line = line_index
            .line_number(last.span.range.end)
            .saturating_sub(1);
        if end_line > start_line {
            ranges.push(FoldingRange {
                start_line,
                start_character: None,
                end_line,
                end_character: None,
                kind: Some(FoldingRangeKind::Imports),
                collapsed_text: Some("import ...".to_string()),
            });
        }
    }

    // 2. Fold multi-line block / Javadoc comments.
    if let Some(tokens) = analysis.tokens(file) {
        for triv in &tokens.trivia {
            if matches!(triv.kind, TriviaKind::BlockComment | TriviaKind::DocComment) {
                let start_line = line_index.line_number(triv.range.start).saturating_sub(1);
                let end_line = line_index
                    .line_number(triv.range.end.saturating_sub(1))
                    .saturating_sub(1);
                if end_line > start_line {
                    ranges.push(FoldingRange {
                        start_line,
                        start_character: None,
                        end_line,
                        end_character: None,
                        kind: Some(FoldingRangeKind::Comment),
                        collapsed_text: Some("/** ... */".to_string()),
                    });
                }
            }
        }

        // 3. Fold multi-line `{ ... }` blocks and text blocks.
        let mut brace_stack: Vec<u32> = Vec::new();
        for tok in &tokens.tokens {
            match tok.kind {
                TokenKind::LBrace => {
                    brace_stack.push(line_index.line_number(tok.range.start).saturating_sub(1));
                }
                TokenKind::RBrace => {
                    if let Some(start_line) = brace_stack.pop() {
                        let end_line = line_index.line_number(tok.range.start).saturating_sub(1);
                        if end_line > start_line + 1 {
                            ranges.push(FoldingRange {
                                start_line,
                                start_character: None,
                                end_line: end_line - 1,
                                end_character: None,
                                kind: Some(FoldingRangeKind::Region),
                                collapsed_text: None,
                            });
                        }
                    }
                }
                TokenKind::TextBlock => {
                    let start_line = line_index.line_number(tok.range.start).saturating_sub(1);
                    let end_line = line_index
                        .line_number(tok.range.end.saturating_sub(1))
                        .saturating_sub(1);
                    if end_line > start_line {
                        ranges.push(FoldingRange {
                            start_line,
                            start_character: None,
                            end_line,
                            end_character: None,
                            kind: Some(FoldingRangeKind::Region),
                            collapsed_text: Some("\"\"\"...\"\"\"".to_string()),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    ranges.sort_by(|a, b| {
        a.start_line
            .cmp(&b.start_line)
            .then_with(|| b.end_line.cmp(&a.end_line))
    });
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Workspace};
    use std::sync::Arc;

    #[test]
    fn folding_ranges_includes_multiline_text_blocks() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file(
            "/F.java",
            "class F {\n    String s = \"\"\"\n        line1\n        line2\n        \"\"\";\n}\n",
        );
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/F.java"))
            .expect("fid");
        let ranges = folding_ranges(&analysis, fid);
        assert!(
            ranges
                .iter()
                .any(|r| r.collapsed_text.as_deref() == Some("\"\"\"...\"\"\""))
        );
    }
}
