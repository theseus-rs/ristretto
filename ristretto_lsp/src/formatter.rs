//! Token- and trivia-preserving Java source formatter (standard 4-space Java / `IntelliJ` style).
//!
//! Preserves comments, text blocks, and manual line breaks (including fluent call chains) while
//! normalizing indentation, intra-line token spacing, blank-line collapsing, and trailing
//! whitespace. Safely formats files even when they contain partial edits or syntax errors.

use crate::position::{PositionEncoding, offset_to_position_raw};
use lsp_types::{FormattingOptions, Position, Range, TextEdit};
use ristretto_compiler::{
    DiagnosticBag, FileId, LineIndex, SourceVersion,
    lexer::{self, TokenKind, TriviaKind},
};

#[derive(Clone, Debug)]
struct Item {
    start: usize,
    end: usize,
    end_line: usize,
    kind: ItemKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ItemKind {
    Token(TokenKind),
    LineComment,
    BlockComment,
    DocComment,
}

/// Format an entire Java document, returning a minimal list of LSP [`TextEdit`]s.
#[must_use]
pub fn format_document(
    text: &str,
    source_version: SourceVersion,
    options: &FormattingOptions,
    encoding: PositionEncoding,
) -> Vec<TextEdit> {
    let formatted = format_source(text, source_version, options);
    if formatted == text {
        return Vec::new();
    }
    let line_index = LineIndex::new(text);
    let end = offset_to_position_raw(
        text,
        &line_index,
        u32::try_from(text.len()).unwrap_or(u32::MAX),
        encoding,
    );
    vec![TextEdit {
        range: Range::new(Position::new(0, 0), end),
        new_text: formatted,
    }]
}

/// Format a specific LSP [`Range`] of a Java document, preserving all lines outside the range.
#[must_use]
pub fn format_range(
    text: &str,
    range: Range,
    source_version: SourceVersion,
    options: &FormattingOptions,
    encoding: PositionEncoding,
) -> Vec<TextEdit> {
    let full = format_source(text, source_version, options);
    if full == text {
        return Vec::new();
    }
    let orig_lines: Vec<&str> = text.split('\n').collect();
    let new_lines: Vec<&str> = full.split('\n').collect();
    let start_line = (range.start.line as usize).min(orig_lines.len().saturating_sub(1));
    let end_line = (range.end.line as usize).min(orig_lines.len().saturating_sub(1));

    // Only apply line-level replacement when the line count matches; otherwise fall back to full
    // edit if blank-line collapsing shifted line numbers inside the selection.
    if orig_lines.len() == new_lines.len() {
        let mut edits = Vec::new();
        let line_index = LineIndex::new(text);
        for line_idx in start_line..=end_line {
            let old_line = orig_lines
                .get(line_idx)
                .copied()
                .unwrap_or("")
                .trim_end_matches('\r');
            let new_line = new_lines
                .get(line_idx)
                .copied()
                .unwrap_or("")
                .trim_end_matches('\r');
            if old_line != new_line
                && let Some(line_range) =
                    line_index.line_range(text, u32::try_from(line_idx + 1).unwrap_or(u32::MAX))
            {
                let start = offset_to_position_raw(text, &line_index, line_range.start, encoding);
                let end = offset_to_position_raw(text, &line_index, line_range.end, encoding);
                edits.push(TextEdit {
                    range: Range::new(start, end),
                    new_text: new_line.to_string(),
                });
            }
        }
        return edits;
    }

    format_document(text, source_version, options, encoding)
}

/// Produce formatted Java source text in standard Java / `IntelliJ` style.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Tracks Java indentation state, multi-line comments/text blocks, and token spacing"
)]
pub fn format_source(
    text: &str,
    source_version: SourceVersion,
    options: &FormattingOptions,
) -> String {
    if text.trim().is_empty() {
        return if options.insert_final_newline.unwrap_or(true) {
            "\n".to_string()
        } else {
            String::new()
        };
    }

    let mut diags = DiagnosticBag::new();
    let stream = lexer::lex(FileId(0), text, source_version, &mut diags);
    let line_index = LineIndex::new(text);
    let line_count = line_index.line_count() as usize;

    let mut per_line: Vec<Vec<Item>> = vec![Vec::new(); line_count];
    let mut covered_lines = vec![false; line_count];

    let mut push_item = |start: usize, end: usize, kind: ItemKind| {
        if start >= end || end > text.len() {
            return;
        }
        let start_line = line_index
            .line_number(u32::try_from(start).unwrap_or(u32::MAX))
            .saturating_sub(1) as usize;
        let end_line = line_index
            .line_number(u32::try_from(end.saturating_sub(1)).unwrap_or(u32::MAX))
            .saturating_sub(1) as usize;
        if let Some(bucket) = per_line.get_mut(start_line) {
            bucket.push(Item {
                start,
                end,
                end_line: end_line.min(line_count.saturating_sub(1)),
                kind,
            });
        }
    };

    for triv in &stream.trivia {
        let kind = match triv.kind {
            TriviaKind::LineComment => ItemKind::LineComment,
            TriviaKind::BlockComment => ItemKind::BlockComment,
            TriviaKind::DocComment => ItemKind::DocComment,
        };
        push_item(triv.range.start as usize, triv.range.end as usize, kind);
    }
    for tok in &stream.tokens {
        if tok.kind == TokenKind::Eof {
            continue;
        }
        let start = tok.range.start as usize;
        let end = tok.range.end as usize;
        // Skip error/unknown tokens that consist solely of non-Java Unicode whitespace
        // (e.g. `\u{000b}`, `\u{00a0}`), which would otherwise be erased by `trim_end()`
        // in `render_line` while still emitting a separator space before the next token.
        if text.get(start..end).is_some_and(|s| s.trim().is_empty()) {
            continue;
        }
        push_item(start, end, ItemKind::Token(tok.kind));
    }
    for bucket in &mut per_line {
        bucket.sort_by_key(|item| item.start);
    }

    // Merge trailing items that follow a multi-line comment or text block on its closing line
    // back onto the originating logical line so no trailing tokens (e.g. `""";` or `/* ... */ x;`)
    // are ever dropped.
    for line_idx in 0..line_count {
        if covered_lines.get(line_idx).copied().unwrap_or(false) {
            continue;
        }
        let mut cur_end = line_idx;
        let mut item_idx = 0;
        while item_idx < per_line.get(line_idx).map_or(0, Vec::len) {
            let item_end = per_line
                .get(line_idx)
                .and_then(|b| b.get(item_idx))
                .map_or(cur_end, |i| i.end_line);
            if item_end > cur_end {
                for covered in covered_lines
                    .iter_mut()
                    .take(item_end + 1)
                    .skip(cur_end + 1)
                {
                    *covered = true;
                }
                let trailing = per_line.get_mut(item_end).map_or_default(std::mem::take);
                if !trailing.is_empty()
                    && let Some(bucket) = per_line.get_mut(line_idx)
                {
                    bucket.extend(trailing);
                }
                cur_end = item_end;
            }
            item_idx += 1;
        }
    }

    let indent_unit = if options.insert_spaces {
        " ".repeat((options.tab_size as usize).clamp(1, 16))
    } else {
        "\t".to_string()
    };

    let mut output_lines: Vec<String> = Vec::with_capacity(line_count);
    let mut brace_depth: usize = 0;
    let mut paren_depth: usize = 0;
    let mut switch_case_extra: usize = 0;
    let mut switch_depths: Vec<usize> = Vec::new();
    let mut prev_ended_with_continuation = false;
    let mut prev_was_blank = false;

    for (line_idx, items) in per_line.iter().enumerate() {
        if covered_lines.get(line_idx).copied().unwrap_or(false) {
            continue;
        }
        if items.is_empty() {
            if !output_lines.is_empty() && !prev_was_blank {
                output_lines.push(String::new());
                prev_was_blank = true;
            }
            continue;
        }
        prev_was_blank = false;

        let first_tok = items.iter().find_map(|i| match i.kind {
            ItemKind::Token(k) => Some(k),
            _ => None,
        });
        let leading_rbrace = items
            .iter()
            .take_while(|i| matches!(i.kind, ItemKind::Token(TokenKind::RBrace)))
            .count();

        let line_brace_depth = brace_depth.saturating_sub(leading_rbrace);
        if leading_rbrace > 0 && switch_depths.last().copied() == Some(line_brace_depth) {
            switch_depths.pop();
            switch_case_extra = 0;
        }

        let is_case_label = matches!(first_tok, Some(TokenKind::KwCase | TokenKind::KwDefault));
        if is_case_label && switch_depths.last().copied() == Some(brace_depth.saturating_sub(1)) {
            switch_case_extra = 0;
        }

        let starts_with_dot = matches!(first_tok, Some(TokenKind::Dot | TokenKind::ColonColon));
        let starts_with_rparen = matches!(first_tok, Some(TokenKind::RParen | TokenKind::RBracket));
        let mut effective_depth = line_brace_depth + switch_case_extra;
        if (paren_depth > 0 && !starts_with_rparen)
            || ((prev_ended_with_continuation || starts_with_dot)
                && leading_rbrace == 0
                && !is_case_label)
        {
            effective_depth += 1;
        }

        let indent = indent_unit.repeat(effective_depth);
        let formatted_line = render_line(text, items, &indent, &indent_unit);
        output_lines.push(formatted_line);

        // Update brace, paren, and switch tracking after this line.
        let mut line_has_switch = false;
        let mut line_has_arrow = false;
        let mut line_has_colon = false;
        let mut last_tok: Option<TokenKind> = None;

        for item in items {
            if let ItemKind::Token(k) = item.kind {
                last_tok = Some(k);
                match k {
                    TokenKind::LBrace => {
                        if line_has_switch {
                            switch_depths.push(brace_depth);
                            line_has_switch = false;
                        }
                        brace_depth += 1;
                    }
                    TokenKind::RBrace => {
                        brace_depth = brace_depth.saturating_sub(1);
                        if switch_depths.last().copied() == Some(brace_depth) {
                            switch_depths.pop();
                            switch_case_extra = 0;
                        }
                    }
                    TokenKind::LParen | TokenKind::LBracket => paren_depth += 1,
                    TokenKind::RParen | TokenKind::RBracket => {
                        paren_depth = paren_depth.saturating_sub(1);
                    }
                    TokenKind::KwSwitch => line_has_switch = true,
                    TokenKind::Arrow => line_has_arrow = true,
                    TokenKind::Colon => line_has_colon = true,
                    _ => {}
                }
            }
        }

        if is_case_label
            && switch_depths.last().copied() == Some(brace_depth.saturating_sub(1))
            && line_has_colon
            && !line_has_arrow
        {
            switch_case_extra = 1;
        }

        prev_ended_with_continuation = match last_tok {
            None => prev_ended_with_continuation,
            Some(
                TokenKind::Semi
                | TokenKind::LBrace
                | TokenKind::RBrace
                | TokenKind::Colon
                | TokenKind::Comma,
            ) => false,
            Some(TokenKind::Arrow) => true,
            Some(TokenKind::RParen) => {
                // Annotations like `@Override` or `if (...)` without brace on same line.
                matches!(
                    first_tok,
                    Some(
                        TokenKind::KwIf
                            | TokenKind::KwElse
                            | TokenKind::KwFor
                            | TokenKind::KwWhile
                            | TokenKind::KwDo
                    )
                )
            }
            Some(k)
                if is_binary_or_assign_op(k)
                    || matches!(k, TokenKind::Dot | TokenKind::Question) =>
            {
                true
            }
            Some(_) => {
                // Annotations alone on a line (`@Override`) do NOT indent the next line.
                if matches!(first_tok, Some(TokenKind::At)) {
                    false
                } else {
                    // Lines starting with `else` without `{` indent the single statement below.
                    matches!(first_tok, Some(TokenKind::KwElse))
                }
            }
        };
        let _ = line_brace_depth;
    }

    // Trim trailing blank lines.
    if options.trim_final_newlines.unwrap_or(true) {
        while output_lines.last().is_some_and(String::is_empty) {
            output_lines.pop();
        }
    }

    let mut result = output_lines.join("\n");
    if options.insert_final_newline.unwrap_or(true) && !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn render_line(text: &str, items: &[Item], indent: &str, indent_unit: &str) -> String {
    let mut out = String::new();
    out.push_str(indent);

    let mut prev: Option<(&Item, &str)> = None;
    let mut prev_prev: Option<TokenKind> = None;
    let mut angle_depth: usize = 0;
    let in_case_label = items.iter().find_map(|i| match i.kind {
        ItemKind::Token(k) => Some(k),
        _ => None,
    }) == Some(TokenKind::KwCase)
        || items.iter().find_map(|i| match i.kind {
            ItemKind::Token(k) => Some(k),
            _ => None,
        }) == Some(TokenKind::KwDefault);
    let mut saw_question_in_line = false;

    for (idx, item) in items.iter().enumerate() {
        let slice = text.get(item.start..item.end).unwrap_or("");
        let is_multiline = matches!(
            item.kind,
            ItemKind::BlockComment | ItemKind::DocComment | ItemKind::Token(TokenKind::TextBlock)
        ) && slice.contains('\n');
        let trimmed = slice.trim_end();
        if !is_multiline && trimmed.is_empty() {
            continue;
        }
        if let Some((prev_item, prev_slice)) = prev
            && out.len() > indent.len()
        {
            let next_kind = items.get(idx + 1).map(|i| i.kind);
            if needs_space(
                prev_prev,
                prev_item.kind,
                prev_slice,
                item.kind,
                slice,
                next_kind,
                angle_depth,
                in_case_label && !saw_question_in_line,
            ) {
                out.push(' ');
            }
        }

        match item.kind {
            ItemKind::BlockComment | ItemKind::DocComment if slice.contains('\n') => {
                format_multiline_comment(slice, indent, &mut out);
            }
            ItemKind::Token(TokenKind::TextBlock) if slice.contains('\n') => {
                format_text_block(slice, indent, indent_unit, &mut out);
            }
            _ => out.push_str(trimmed),
        }

        if let Some((prev_item, _)) = prev
            && let ItemKind::Token(k) = prev_item.kind
        {
            prev_prev = Some(k);
        }
        if let ItemKind::Token(k) = item.kind {
            if k == TokenKind::Question && angle_depth == 0 {
                saw_question_in_line = true;
            }
            if k == TokenKind::Lt
                && looks_like_generic_open(
                    prev.map(|(p, _)| p.kind),
                    items.get(idx + 1).map(|n| n.kind),
                )
            {
                angle_depth += 1;
            } else if k == TokenKind::Gt && angle_depth > 0 {
                angle_depth -= 1;
            } else if k == TokenKind::GtGt && angle_depth > 0 {
                angle_depth = angle_depth.saturating_sub(2);
            } else if k == TokenKind::GtGtGt && angle_depth > 0 {
                angle_depth = angle_depth.saturating_sub(3);
            }
        }
        prev = Some((item, slice));
    }

    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
    out
}

fn format_multiline_comment(raw: &str, indent: &str, out: &mut String) {
    let mut lines = raw.lines();
    if let Some(first) = lines.next() {
        out.push_str(first.trim_end());
    }
    for line in lines {
        out.push('\n');
        let trimmed = line.trim();
        out.push_str(indent);
        if trimmed.is_empty() {
            out.push_str(" *");
        } else if trimmed.starts_with('*') {
            out.push(' ');
            out.push_str(trimmed);
        } else {
            out.push_str(" * ");
            out.push_str(trimmed);
        }
    }
}

fn format_text_block(raw: &str, indent: &str, indent_unit: &str, out: &mut String) {
    // Preserve text-block relative indentation by re-anchoring incidental whitespace cleanly.
    let lines: Vec<&str> = raw.split('\n').collect();
    let Some((first, rest)) = lines.split_first() else {
        out.push_str(raw);
        return;
    };
    out.push_str(first.trim_end_matches('\r'));
    let min_indent = rest
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
        .min()
        .unwrap_or(0);
    let target_prefix = format!("{indent}{indent_unit}");
    for line in rest {
        out.push('\n');
        let clean = line.trim_end_matches('\r');
        if clean.trim().is_empty() {
            continue;
        }
        let stripped = clean.get(min_indent.min(clean.len())..).unwrap_or(clean);
        out.push_str(&target_prefix);
        out.push_str(stripped);
    }
}

fn looks_like_generic_open(prev: Option<ItemKind>, next: Option<ItemKind>) -> bool {
    matches!(
        prev,
        Some(ItemKind::Token(
            TokenKind::Ident
                | TokenKind::Dot
                | TokenKind::KwPublic
                | TokenKind::KwPrivate
                | TokenKind::KwProtected
                | TokenKind::KwStatic
                | TokenKind::KwFinal
                | TokenKind::KwAbstract
                | TokenKind::KwDefault
                | TokenKind::KwSynchronized
        ))
    ) && matches!(
        next,
        Some(ItemKind::Token(
            TokenKind::Ident | TokenKind::Question | TokenKind::Gt
        ))
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Java spacing rules need surrounding token context, generic depth, and case-label state"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Java spacing rules cover keywords, generics, unary/binary operators, and comments"
)]
fn needs_space(
    prev_prev: Option<TokenKind>,
    prev_kind: ItemKind,
    prev_text: &str,
    cur_kind: ItemKind,
    cur_text: &str,
    next_kind: Option<ItemKind>,
    angle_depth: usize,
    in_case_label: bool,
) -> bool {
    // Always separate comments from code.
    if matches!(
        prev_kind,
        ItemKind::LineComment | ItemKind::BlockComment | ItemKind::DocComment
    ) || matches!(
        cur_kind,
        ItemKind::LineComment | ItemKind::BlockComment | ItemKind::DocComment
    ) {
        return true;
    }

    let (ItemKind::Token(p), ItemKind::Token(c)) = (prev_kind, cur_kind) else {
        return false;
    };

    // Never space around `.` or `::`, or after `@`, or before `,` / `;` / `)` / `]` / `...`.
    if matches!(
        p,
        TokenKind::Dot
            | TokenKind::ColonColon
            | TokenKind::At
            | TokenKind::LParen
            | TokenKind::LBracket
    ) {
        return false;
    }
    if matches!(
        c,
        TokenKind::Dot
            | TokenKind::ColonColon
            | TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Ellipsis
    ) {
        return false;
    }

    // No space inside empty braces `{}` or before `[` in arrays (`String[]`, `a[0]`).
    if p == TokenKind::LBrace && c == TokenKind::RBrace {
        return false;
    }
    if c == TokenKind::LBracket {
        return matches!(
            p,
            TokenKind::KwReturn
                | TokenKind::Eq
                | TokenKind::Comma
                | TokenKind::Arrow
                | TokenKind::Colon
                | TokenKind::Question
        ) || is_binary_or_assign_op(p);
    }

    // Space before `{`, after `,`, after `;`, around `->`.
    if c == TokenKind::LBrace {
        return !matches!(
            p,
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace
        );
    }
    if p == TokenKind::LBrace || c == TokenKind::RBrace {
        return true;
    }
    if matches!(p, TokenKind::Comma | TokenKind::Semi | TokenKind::Arrow) || c == TokenKind::Arrow {
        return true;
    }

    // Keywords followed by `(` get a space (`if (`, `for (`, `while (`, `switch (`, `catch (`, `synchronized (`, `try (`, `case ... when (`).
    if c == TokenKind::LParen {
        return matches!(
            p,
            TokenKind::KwIf
                | TokenKind::KwFor
                | TokenKind::KwWhile
                | TokenKind::KwSwitch
                | TokenKind::KwCatch
                | TokenKind::KwSynchronized
                | TokenKind::KwTry
                | TokenKind::KwReturn
                | TokenKind::KwThrow
                | TokenKind::KwAssert
                | TokenKind::KwCase
                | TokenKind::Colon
                | TokenKind::Question
        ) || (in_case_label && p == TokenKind::Ident && prev_text == "when")
            || is_binary_or_assign_op(p);
    }

    // Generics: no space before `<` after identifier (`List<String>`), no space after `<` or before `>` when in generic.
    if c == TokenKind::Lt && looks_like_generic_open(Some(prev_kind), next_kind) {
        return matches!(
            p,
            TokenKind::KwPublic
                | TokenKind::KwPrivate
                | TokenKind::KwProtected
                | TokenKind::KwStatic
                | TokenKind::KwFinal
                | TokenKind::KwAbstract
                | TokenKind::KwDefault
                | TokenKind::KwSynchronized
        );
    }
    if angle_depth > 0 {
        if p == TokenKind::Lt || matches!(c, TokenKind::Gt | TokenKind::GtGt | TokenKind::GtGtGt) {
            return false;
        }
        if p == TokenKind::Question && c == TokenKind::Gt {
            return false;
        }
    }

    // Unary prefix operators (`!flag`, `-1`, `~bits`, `++i`, `--i`).
    if matches!(
        p,
        TokenKind::Bang | TokenKind::Tilde | TokenKind::PlusPlus | TokenKind::MinusMinus
    ) {
        return matches!(
            c,
            TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::Eq
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::AmpAmp
                | TokenKind::PipePipe
        );
    }
    if matches!(c, TokenKind::PlusPlus | TokenKind::MinusMinus)
        && matches!(
            p,
            TokenKind::Ident | TokenKind::RParen | TokenKind::RBracket
        )
    {
        return false;
    }
    if matches!(p, TokenKind::Plus | TokenKind::Minus) && is_unary_context(prev_prev) {
        return false;
    }

    // Colon: no space before `:` in `case X:` / `case Color.RED:` / `default:`, space in ternary `a ? b : c` and enhanced `for (var x : xs)`.
    if c == TokenKind::Colon {
        return !in_case_label
            && !matches!(
                p,
                TokenKind::KwDefault
                    | TokenKind::IntLiteral
                    | TokenKind::CharLiteral
                    | TokenKind::StringLiteral
            )
            && !matches!(prev_prev, Some(TokenKind::KwCase));
    }
    if p == TokenKind::Colon {
        return true;
    }

    // `?` ternary vs wildcard `<?>`.
    if c == TokenKind::Question {
        return angle_depth == 0;
    }
    if p == TokenKind::Question {
        return c != TokenKind::Comma && c != TokenKind::Gt;
    }

    // Binary / assignment operators get spaces on both sides.
    if is_binary_or_assign_op(p) || is_binary_or_assign_op(c) {
        return true;
    }

    // After `)` or `]` or `>` before identifier/keyword/literal (e.g. casts `(int) x`, `String[] args`, `List<String> list`).
    if matches!(
        p,
        TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Gt
            | TokenKind::GtGt
            | TokenKind::GtGtGt
    ) {
        return true;
    }

    // Default between adjacent words/keywords/literals/identifiers.
    let _ = cur_text;
    true
}

const fn is_unary_context(prev_prev: Option<TokenKind>) -> bool {
    matches!(
        prev_prev,
        None | Some(
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Colon
                | TokenKind::Question
                | TokenKind::Arrow
                | TokenKind::KwReturn
                | TokenKind::KwThrow
                | TokenKind::KwCase
                | TokenKind::Eq
                | TokenKind::PlusEq
                | TokenKind::MinusEq
                | TokenKind::StarEq
                | TokenKind::SlashEq
                | TokenKind::PercentEq
                | TokenKind::AmpAmp
                | TokenKind::PipePipe
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
        )
    )
}

const fn is_binary_or_assign_op(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::AmpEq
            | TokenKind::PipeEq
            | TokenKind::CaretEq
            | TokenKind::LtLtEq
            | TokenKind::GtGtEq
            | TokenKind::GtGtGtEq
            | TokenKind::EqEq
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Amp
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::AmpAmp
            | TokenKind::PipePipe
            | TokenKind::LtLt
            | TokenKind::GtGt
            | TokenKind::GtGtGt
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_opts() -> FormattingOptions {
        FormattingOptions {
            tab_size: 4,
            insert_spaces: true,
            trim_trailing_whitespace: Some(true),
            insert_final_newline: Some(true),
            trim_final_newlines: Some(true),
            ..FormattingOptions::default()
        }
    }

    #[test]
    fn test_format_indentation_and_spacing() {
        let input = "public class Main{\npublic static void main(String[]args){\nint x=1+2;\nif(x>0){\nSystem.out.println(x);\n}\n}\n}\n";
        let expected = "public class Main {\n    public static void main(String[] args) {\n        int x = 1 + 2;\n        if (x > 0) {\n            System.out.println(x);\n        }\n    }\n}\n";
        assert_eq!(
            format_source(input, SourceVersion::Java25, &default_opts()),
            expected
        );
    }

    #[test]
    fn test_format_preserves_compact_source_and_generics() {
        let input = "import java.util.List;\n\nvoid main() {\n    List<String> items = List.of(\"a\", \"b\");\n    IO.println(items);\n}\n";
        assert_eq!(
            format_source(input, SourceVersion::Java25, &default_opts()),
            input
        );
    }

    #[test]
    fn test_format_preserves_trailing_tokens_after_text_block_and_comment() {
        let input = "class Main {\n    void run() {\n        String s = \"\"\"\n            hello\n            \"\"\";\n        foo(/* a\n            b */ bar);\n        Map<String, List<List<String>>> m = null;\n        when(bar);\n        switch (m) {\n            case Color.RED:\n                break;\n        }\n    }\n}\n";
        let formatted = format_source(input, SourceVersion::Java25, &default_opts());
        assert!(formatted.contains("\"\"\";"), "formatted:\n{formatted}");
        assert!(formatted.contains("*/ bar);"), "formatted:\n{formatted}");
        assert!(
            formatted.contains("Map<String, List<List<String>>> m = null;"),
            "formatted:\n{formatted}"
        );
        assert!(formatted.contains("when(bar);"), "formatted:\n{formatted}");
        assert!(
            formatted.contains("case Color.RED:"),
            "formatted:\n{formatted}"
        );
    }

    #[test]
    fn test_format_idempotent_with_non_java_whitespace_and_control_chars() {
        let opts = default_opts();
        for input in [
            "\u{000b}\0 \u{fffd}\n",
            "\u{00a0}\0 \u{fffd}\n",
            "\u{3000}class A {}\n",
            "\0 \u{fffd}\n",
            " \u{000b} \u{00a0}\n",
        ] {
            let once = format_source(input, SourceVersion::Java25, &opts);
            let twice = format_source(&once, SourceVersion::Java25, &opts);
            assert_eq!(once, twice, "formatter idempotency violated for {input:?}");
        }
    }

    #[test]
    fn covers_formatter_comments_wildcards_tabs_and_text_blocks() {
        let tab_opts = FormattingOptions {
            tab_size: 4,
            insert_spaces: false,
            trim_trailing_whitespace: Some(true),
            insert_final_newline: Some(false),
            trim_final_newlines: Some(false),
            ..FormattingOptions::default()
        };
        let src = "class T {\n/**\n\n * doc\nplain\n*/\nvoid f(List<?> a, List<List<List<String>>> b) {\nString s = \"\"\"\n\n  hi\n  \"\"\";\nboolean z = !+a.hashCode();\n}\n}\n\n";
        let out = format_source(src, SourceVersion::Java25, &tab_opts);
        assert!(out.contains("List<?>"));
        assert!(out.contains("List<List<List<String>>>"));
        assert!(out.contains(" *"));
        assert_eq!(format_source("", SourceVersion::Java25, &tab_opts), "");
        assert_eq!(
            format_source("   \n", SourceVersion::Java25, &default_opts()),
            "\n"
        );
    }
}
