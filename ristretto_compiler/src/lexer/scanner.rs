use super::token::{Token, TokenKind, TokenStream, Trivia, TriviaKind};
use crate::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use crate::span::{FileId, Span, TextRange};
use crate::version::SourceVersion;
use icu_properties::{CodePointMapData, props::GeneralCategory as Category};

/// Lex `source` for `file_id` under the given `version`, preserving comment trivia and recording
/// any lexical diagnostics.
#[must_use]
pub fn lex(
    file_id: FileId,
    source: &str,
    version: SourceVersion,
    diagnostics: &mut DiagnosticBag,
) -> TokenStream {
    lex_with_options(file_id, source, version, true, diagnostics)
}

/// Lex `source` for `file_id` under the given `version`, optionally collecting comment [`Trivia`]
/// (enabled for LSP workspaces, disabled for batch compilation builds).
#[must_use]
pub fn lex_with_options(
    file_id: FileId,
    source: &str,
    version: SourceVersion,
    preserve_trivia: bool,
    diagnostics: &mut DiagnosticBag,
) -> TokenStream {
    let (decoded_opt, offset_map, isolated_surrogates) =
        preprocess_unicode_escapes(file_id, source, diagnostics);
    let text = decoded_opt.as_deref().unwrap_or(source);
    let est_tokens = text.len() / 10 + 16;
    let has_decoded = offset_map.is_some();
    let mut lexer = Lexer {
        file_id,
        text,
        bytes: text.as_bytes(),
        pos: 0,
        version,
        offset_map: offset_map.as_deref(),
        normalized: None,
        orig_len: u32::try_from(source.len()).unwrap_or(u32::MAX),
        tokens: Vec::with_capacity(est_tokens),
        decoded_ranges: if has_decoded {
            Vec::with_capacity(est_tokens)
        } else {
            Vec::new()
        },
        trivia: Vec::new(),
        preserve_trivia,
        diagnostics,
    };
    lexer.lex_all();
    let Lexer {
        tokens,
        trivia,
        normalized,
        decoded_ranges,
        ..
    } = lexer;
    TokenStream {
        tokens,
        trivia,
        decoded_text: normalized.or(decoded_opt),
        decoded_ranges,
        isolated_surrogates,
    }
}

/// JLS §3.3 Unicode escape translation (`\uXXXX`).
///
/// Fast path: if no `\` followed by `u` occurs anywhere in `source`, returns `(None, None, Vec::new())`
/// with zero allocations.
type PreprocessedSource = (Option<String>, Option<Vec<u32>>, Vec<(u32, u16)>);

#[expect(
    clippy::too_many_lines,
    reason = "JLS §3.3 Unicode escape preprocessor tracks even/odd backslashes and byte offset mapping"
)]
fn preprocess_unicode_escapes(
    file_id: FileId,
    source: &str,
    diagnostics: &mut DiagnosticBag,
) -> PreprocessedSource {
    let bytes = source.as_bytes();
    let mut has_unicode_escape = false;
    let mut scan = 0usize;
    while scan < bytes.len() {
        let Some(slice) = bytes.get(scan..) else {
            break;
        };
        let Some(rel) = memchr::memchr(b'\\', slice) else {
            break;
        };
        let idx = scan + rel;
        if bytes.get(idx + 1) == Some(&b'u') {
            has_unicode_escape = true;
            break;
        }
        scan = idx + 1;
    }
    if !has_unicode_escape {
        return (None, None, Vec::new());
    }

    let mut out = String::with_capacity(source.len());
    // `offset_map[decoded_byte_idx]` = original byte offset. Includes trailing sentinel `source.len()`.
    let mut offset_map = Vec::with_capacity(source.len() + 1);
    let mut isolated_surrogates = Vec::new();
    let mut i = 0usize;
    let mut consecutive_backslashes = 0usize;

    while i < bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\\' {
            // JLS §3.3: a `\uXXXX` escape is eligible iff preceded by an even number of raw `\`
            // characters. Characters produced by translated escapes (including `\u005c`) never
            // participate in further Unicode escape eligibility.
            if consecutive_backslashes.is_multiple_of(2) && bytes.get(i + 1) == Some(&b'u') {
                let start = i;
                let mut j = i + 1;
                while bytes.get(j) == Some(&b'u') {
                    j += 1;
                }
                if let Some(hex_slice) = bytes.get(j..j + 4)
                    && let Some(code_unit) = parse_hex4(hex_slice)
                {
                    let orig_start = u32::try_from(start).unwrap_or(u32::MAX);
                    // Handle UTF-16 surrogate pairs formed by two consecutive `\uXXXX\uYYYY` escapes.
                    if (0xD800..=0xDBFF).contains(&code_unit)
                        && bytes.get(j + 4) == Some(&b'\\')
                        && bytes.get(j + 5) == Some(&b'u')
                    {
                        let mut k = j + 5;
                        while bytes.get(k) == Some(&b'u') {
                            k += 1;
                        }
                        if let Some(low_hex) = bytes.get(k..k + 4)
                            && let Some(low) = parse_hex4(low_hex)
                            && (0xDC00..=0xDFFF).contains(&low)
                        {
                            let cp = 0x10000
                                + ((u32::from(code_unit) - 0xD800) << 10)
                                + (u32::from(low) - 0xDC00);
                            if let Some(ch) = char::from_u32(cp) {
                                push_mapped_char(&mut out, &mut offset_map, ch, orig_start);
                                i = k + 4;
                                consecutive_backslashes = 0;
                                continue;
                            }
                        }
                    }
                    if let Some(ch) = char::from_u32(u32::from(code_unit)) {
                        push_mapped_char(&mut out, &mut offset_map, ch, orig_start);
                    } else {
                        // Rust `String` cannot hold an unpaired UTF-16 surrogate. Emit a
                        // placeholder char and record its exact decoded byte offset out-of-band
                        // so literal decoders recover the code unit without colliding with
                        // literal `\uXXXX` sequences (such as `\u005cuD800`).
                        let placeholder_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
                        isolated_surrogates.push((placeholder_offset, code_unit));
                        push_mapped_char(
                            &mut out,
                            &mut offset_map,
                            char::REPLACEMENT_CHARACTER,
                            orig_start,
                        );
                    }
                    consecutive_backslashes = 0;
                    i = j + 4;
                    continue;
                }
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::LEX,
                        Span::new(
                            file_id,
                            TextRange::from_usize(start, (j + 4).min(bytes.len())),
                        ),
                        "illegal unicode escape",
                    )
                    .with_help(
                        "Unicode escapes must have exactly four hexadecimal digits: `\\uXXXX`",
                    ),
                );
            }
            let orig = u32::try_from(i).unwrap_or(u32::MAX);
            out.push('\\');
            offset_map.push(orig);
            consecutive_backslashes += 1;
            i += 1;
        } else {
            consecutive_backslashes = 0;
            if b < 0x80 {
                out.push(char::from(b));
                offset_map.push(u32::try_from(i).unwrap_or(u32::MAX));
                i += 1;
            } else if let Some(ch) = source.get(i..).and_then(|s| s.chars().next()) {
                let orig = u32::try_from(i).unwrap_or(u32::MAX);
                push_mapped_char(&mut out, &mut offset_map, ch, orig);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
        }
    }
    offset_map.push(u32::try_from(source.len()).unwrap_or(u32::MAX));
    (Some(out), Some(offset_map), isolated_surrogates)
}

fn push_mapped_char(out: &mut String, map: &mut Vec<u32>, ch: char, orig_offset: u32) {
    let before = out.len();
    out.push(ch);
    let added = out.len() - before;
    for _ in 0..added {
        map.push(orig_offset);
    }
}

fn parse_hex4(bytes: &[u8]) -> Option<u16> {
    let mut val = 0u16;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => u16::from(b - b'0'),
            b'a'..=b'f' => u16::from(b - b'a' + 10),
            b'A'..=b'F' => u16::from(b - b'A' + 10),
            _ => return None,
        };
        val = (val << 4) | digit;
    }
    Some(val)
}

struct Lexer<'a> {
    file_id: FileId,
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    version: SourceVersion,
    offset_map: Option<&'a [u32]>,
    orig_len: u32,
    normalized: Option<String>,
    tokens: Vec<Token>,
    decoded_ranges: Vec<TextRange>,
    trivia: Vec<Trivia>,
    preserve_trivia: bool,
    diagnostics: &'a mut DiagnosticBag,
}

impl Lexer<'_> {
    #[inline]
    fn map_offset(&self, decoded_pos: usize) -> u32 {
        if let Some(map) = self.offset_map {
            map.get(decoded_pos).copied().unwrap_or(self.orig_len)
        } else {
            u32::try_from(decoded_pos).unwrap_or(u32::MAX)
        }
    }

    #[inline]
    fn make_range(&self, start: usize, end: usize) -> (TextRange, TextRange) {
        let orig = TextRange::new(self.map_offset(start), self.map_offset(end));
        let dec = TextRange::from_usize(start, end);
        (orig, dec)
    }

    #[inline]
    fn push_token(&mut self, kind: TokenKind, start: usize, end: usize) {
        let (range, decoded_range) = self.make_range(start, end);
        self.tokens.push(Token { kind, range });
        if self.offset_map.is_some() || self.normalized.is_some() {
            self.decoded_ranges.push(decoded_range);
        }
    }

    #[inline]
    fn error_with_help(
        &mut self,
        start: usize,
        end: usize,
        message: impl Into<String>,
        help: impl Into<String>,
    ) {
        let (range, _) = self.make_range(start, end);
        self.diagnostics.push(
            Diagnostic::error(DiagnosticCode::LEX, Span::new(self.file_id, range), message)
                .with_help(help),
        );
    }

    #[inline]
    fn version_error_with_help(
        &mut self,
        start: usize,
        end: usize,
        message: impl Into<String>,
        help: impl Into<String>,
    ) {
        let (range, _) = self.make_range(start, end);
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::VERSION,
                Span::new(self.file_id, range),
                message,
            )
            .with_help(help),
        );
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "main lexer dispatch table covers all Java 1.0–25 operators and literals"
    )]
    fn lex_all(&mut self) {
        let len = self.bytes.len();
        while self.pos < len {
            let b = self.bytes.get(self.pos).copied().unwrap_or(0);
            match b {
                // Whitespace (JLS §3.6: SP, HT, FF, CR, LF) and SUB (0x1A at EOF per JLS §3.5)
                b' ' | b'\t' | b'\x0C' | b'\r' | b'\n' => {
                    self.pos += 1;
                }
                0x1A if self.pos + 1 == len => {
                    self.pos += 1;
                }
                // Comments or `/` or `/=`
                b'/' => self.lex_slash(),
                // Identifiers & keywords (ASCII fast path)
                b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => self.lex_ident_or_keyword(),
                // Numeric literals
                b'0'..=b'9' => self.lex_number(),
                // `.` vs `.5` float literal vs `...` ellipsis
                b'.' => {
                    if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                        self.lex_number();
                    } else if self.peek_at(1) == Some(b'.') && self.peek_at(2) == Some(b'.') {
                        let s = self.pos;
                        self.pos += 3;
                        self.push_token(TokenKind::Ellipsis, s, self.pos);
                    } else {
                        let s = self.pos;
                        self.pos += 1;
                        self.push_token(TokenKind::Dot, s, self.pos);
                    }
                }
                // String literal or Text block
                b'"' => {
                    if self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') {
                        self.lex_text_block();
                    } else {
                        self.lex_string();
                    }
                }
                // Character literal
                b'\'' => self.lex_char(),
                // Single-char separators
                b'(' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::LParen, s, self.pos);
                }
                b')' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::RParen, s, self.pos);
                }
                b'{' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::LBrace, s, self.pos);
                }
                b'}' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::RBrace, s, self.pos);
                }
                b'[' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::LBracket, s, self.pos);
                }
                b']' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::RBracket, s, self.pos);
                }
                b';' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::Semi, s, self.pos);
                }
                b',' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::Comma, s, self.pos);
                }
                b'@' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::At, s, self.pos);
                }
                b'~' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::Tilde, s, self.pos);
                }
                b'?' => {
                    let s = self.pos;
                    self.pos += 1;
                    self.push_token(TokenKind::Question, s, self.pos);
                }
                // Multi-char operators
                b':' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b':') {
                        self.pos += 2;
                        self.push_token(TokenKind::ColonColon, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Colon, s, self.pos);
                    }
                }
                b'=' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b'=') {
                        self.pos += 2;
                        self.push_token(TokenKind::EqEq, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Eq, s, self.pos);
                    }
                }
                b'!' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b'=') {
                        self.pos += 2;
                        self.push_token(TokenKind::BangEq, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Bang, s, self.pos);
                    }
                }
                b'<' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::LtEq, s, self.pos);
                        }
                        Some(b'<') => {
                            if self.peek_at(2) == Some(b'=') {
                                self.pos += 3;
                                self.push_token(TokenKind::LtLtEq, s, self.pos);
                            } else {
                                self.pos += 2;
                                self.push_token(TokenKind::LtLt, s, self.pos);
                            }
                        }
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Lt, s, self.pos);
                        }
                    }
                }
                b'>' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::GtEq, s, self.pos);
                        }
                        Some(b'>') => match self.peek_at(2) {
                            Some(b'=') => {
                                self.pos += 3;
                                self.push_token(TokenKind::GtGtEq, s, self.pos);
                            }
                            Some(b'>') => {
                                if self.peek_at(3) == Some(b'=') {
                                    self.pos += 4;
                                    self.push_token(TokenKind::GtGtGtEq, s, self.pos);
                                } else {
                                    self.pos += 3;
                                    self.push_token(TokenKind::GtGtGt, s, self.pos);
                                }
                            }
                            _ => {
                                self.pos += 2;
                                self.push_token(TokenKind::GtGt, s, self.pos);
                            }
                        },
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Gt, s, self.pos);
                        }
                    }
                }
                b'+' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'+') => {
                            self.pos += 2;
                            self.push_token(TokenKind::PlusPlus, s, self.pos);
                        }
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::PlusEq, s, self.pos);
                        }
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Plus, s, self.pos);
                        }
                    }
                }
                b'-' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'-') => {
                            self.pos += 2;
                            self.push_token(TokenKind::MinusMinus, s, self.pos);
                        }
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::MinusEq, s, self.pos);
                        }
                        Some(b'>') => {
                            self.pos += 2;
                            self.push_token(TokenKind::Arrow, s, self.pos);
                        }
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Minus, s, self.pos);
                        }
                    }
                }
                b'*' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b'=') {
                        self.pos += 2;
                        self.push_token(TokenKind::StarEq, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Star, s, self.pos);
                    }
                }
                b'%' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b'=') {
                        self.pos += 2;
                        self.push_token(TokenKind::PercentEq, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Percent, s, self.pos);
                    }
                }
                b'&' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'&') => {
                            self.pos += 2;
                            self.push_token(TokenKind::AmpAmp, s, self.pos);
                        }
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::AmpEq, s, self.pos);
                        }
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Amp, s, self.pos);
                        }
                    }
                }
                b'|' => {
                    let s = self.pos;
                    match self.peek_at(1) {
                        Some(b'|') => {
                            self.pos += 2;
                            self.push_token(TokenKind::PipePipe, s, self.pos);
                        }
                        Some(b'=') => {
                            self.pos += 2;
                            self.push_token(TokenKind::PipeEq, s, self.pos);
                        }
                        _ => {
                            self.pos += 1;
                            self.push_token(TokenKind::Pipe, s, self.pos);
                        }
                    }
                }
                b'^' => {
                    let s = self.pos;
                    if self.peek_at(1) == Some(b'=') {
                        self.pos += 2;
                        self.push_token(TokenKind::CaretEq, s, self.pos);
                    } else {
                        self.pos += 1;
                        self.push_token(TokenKind::Caret, s, self.pos);
                    }
                }
                // Non-ASCII UTF-8: check Unicode Java identifier start or BOM
                _ if b >= 0x80 => {
                    if let Some(ch) = self.text.get(self.pos..).and_then(|s| s.chars().next()) {
                        if ch == '\u{FEFF}' && self.pos == 0 {
                            // Leading UTF-8 BOM
                            self.pos += ch.len_utf8();
                        } else if is_java_ident_start(ch) {
                            self.lex_ident_or_keyword();
                        } else {
                            let s = self.pos;
                            self.pos += ch.len_utf8();
                            self.error_with_help(
                                s,
                                self.pos,
                                format!("illegal character: '{ch}'"),
                                "remove or replace the unexpected character",
                            );
                            self.push_token(TokenKind::Invalid, s, self.pos);
                        }
                    } else {
                        self.pos += 1;
                    }
                }
                _ => {
                    let s = self.pos;
                    self.pos += 1;
                    self.error_with_help(
                        s,
                        self.pos,
                        format!("illegal character: '{}'", char::from(b)),
                        "remove or replace the unexpected character",
                    );
                    self.push_token(TokenKind::Invalid, s, self.pos);
                }
            }
        }
        self.push_token(TokenKind::Eof, self.pos, self.pos);
    }

    fn lex_slash(&mut self) {
        let start = self.pos;
        match self.peek_at(1) {
            Some(b'/') => {
                self.pos += 2;
                if let Some(slice) = self.bytes.get(self.pos..) {
                    let end = memchr::memchr2(b'\n', b'\r', slice).unwrap_or(slice.len());
                    self.pos += end;
                }
                if self.preserve_trivia {
                    let (range, _) = self.make_range(start, self.pos);
                    self.trivia.push(Trivia {
                        kind: TriviaKind::LineComment,
                        range,
                    });
                }
            }
            Some(b'*') => {
                let is_doc = self.preserve_trivia
                    && self.peek_at(2) == Some(b'*')
                    && self.peek_at(3) != Some(b'/');
                self.pos += 2;
                let mut closed = false;
                while self.pos < self.bytes.len() {
                    let Some(slice) = self.bytes.get(self.pos..) else {
                        break;
                    };
                    let Some(rel) = memchr::memchr(b'*', slice) else {
                        self.pos = self.bytes.len();
                        break;
                    };
                    self.pos += rel + 1;
                    if self.peek() == Some(b'/') {
                        self.pos += 1;
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    self.error_with_help(
                        start,
                        self.pos,
                        "unclosed comment",
                        "close the block comment with `*/`",
                    );
                }
                if self.preserve_trivia {
                    let (range, _) = self.make_range(start, self.pos);
                    self.trivia.push(Trivia {
                        kind: if is_doc {
                            TriviaKind::DocComment
                        } else {
                            TriviaKind::BlockComment
                        },
                        range,
                    });
                }
            }
            Some(b'=') => {
                self.pos += 2;
                self.push_token(TokenKind::SlashEq, start, self.pos);
            }
            _ => {
                self.pos += 1;
                self.push_token(TokenKind::Slash, start, self.pos);
            }
        }
    }

    fn lex_ident_or_keyword(&mut self) {
        let start = self.pos;
        let mut ignorable = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                self.pos += 1;
            } else if !(0x20..0x7f).contains(&b) {
                let Some(ch) = self.text.get(self.pos..).and_then(|s| s.chars().next()) else {
                    break;
                };
                if !is_java_ident_part(ch) {
                    break;
                }
                ignorable |= is_ignorable_ident_char(ch);
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let mut lexeme = self.text.get(start..self.pos).unwrap_or("");
        if ignorable {
            // Keep decoded offsets stable for subsequent tokens and preserve the full
            // original range for diagnostics. Only the spelling used for lookup shrinks.
            let mut spelling: String = lexeme
                .chars()
                .filter(|&c| !is_ignorable_ident_char(c))
                .collect();
            let end = start + spelling.len();
            spelling.extend(std::iter::repeat_n(' ', self.pos - end));
            let text = self.normalized.get_or_insert_with(|| self.text.to_owned());
            text.replace_range(start..self.pos, &spelling);
            lexeme = text.get(start..end).unwrap_or("");
        }
        let kind = match lexeme {
            "abstract" => TokenKind::KwAbstract,
            "assert" if self.version.supports_assert() => TokenKind::KwAssert,
            "boolean" => TokenKind::KwBoolean,
            "break" => TokenKind::KwBreak,
            "byte" => TokenKind::KwByte,
            "case" => TokenKind::KwCase,
            "catch" => TokenKind::KwCatch,
            "char" => TokenKind::KwChar,
            "class" => TokenKind::KwClass,
            "const" => TokenKind::KwConst,
            "continue" => TokenKind::KwContinue,
            "default" => TokenKind::KwDefault,
            "do" => TokenKind::KwDo,
            "double" => TokenKind::KwDouble,
            "else" => TokenKind::KwElse,
            "enum" if self.version.has_enum_keyword() => TokenKind::KwEnum,
            "extends" => TokenKind::KwExtends,
            "false" => TokenKind::KwFalse,
            "final" => TokenKind::KwFinal,
            "finally" => TokenKind::KwFinally,
            "float" => TokenKind::KwFloat,
            "for" => TokenKind::KwFor,
            "goto" => TokenKind::KwGoto,
            "if" => TokenKind::KwIf,
            "implements" => TokenKind::KwImplements,
            "import" => TokenKind::KwImport,
            "instanceof" => TokenKind::KwInstanceof,
            "int" => TokenKind::KwInt,
            "interface" => TokenKind::KwInterface,
            "long" => TokenKind::KwLong,
            "native" => TokenKind::KwNative,
            "new" => TokenKind::KwNew,
            "null" => TokenKind::KwNull,
            "package" => TokenKind::KwPackage,
            "private" => TokenKind::KwPrivate,
            "protected" => TokenKind::KwProtected,
            "public" => TokenKind::KwPublic,
            "return" => TokenKind::KwReturn,
            "short" => TokenKind::KwShort,
            "static" => TokenKind::KwStatic,
            "strictfp" if self.version.has_strictfp_keyword() => TokenKind::KwStrictfp,
            "super" => TokenKind::KwSuper,
            "switch" => TokenKind::KwSwitch,
            "synchronized" => TokenKind::KwSynchronized,
            "this" => TokenKind::KwThis,
            "throw" => TokenKind::KwThrow,
            "throws" => TokenKind::KwThrows,
            "transient" => TokenKind::KwTransient,
            "true" => TokenKind::KwTrue,
            "try" => TokenKind::KwTry,
            "void" => TokenKind::KwVoid,
            "volatile" => TokenKind::KwVolatile,
            "while" => TokenKind::KwWhile,
            "_" if self.version.is_underscore_keyword() => TokenKind::KwUnderscore,
            _ => TokenKind::Ident,
        };
        let decoded_end = start + lexeme.len();
        if ignorable && self.decoded_ranges.is_empty() {
            // Lazily backfill decoded ranges for preceding tokens when an ignorable identifier
            // char first introduces a `normalized` buffer on a file without `\uXXXX` escapes.
            self.decoded_ranges.reserve(self.tokens.len() + 1);
            self.decoded_ranges
                .extend(self.tokens.iter().map(|t| t.range));
        }
        self.push_token(kind, start, self.pos);
        if ignorable && let Some(dec) = self.decoded_ranges.last_mut() {
            *dec = TextRange::from_usize(start, decoded_end);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "JLS §3.10 numeric literal scanner handles decimal, hex, octal, binary, and hex floats"
    )]
    fn lex_number(&mut self) {
        let start = self.pos;
        let mut is_float = false;
        let mut is_hex = false;

        if self.peek() == Some(b'0') {
            match self.peek_at(1) {
                Some(b'x' | b'X') => {
                    is_hex = true;
                    self.pos += 2;
                    let digit_start = self.pos;
                    self.consume_digits(|b| b.is_ascii_hexdigit());
                    if self.peek() == Some(b'.') {
                        is_float = true;
                        self.pos += 1;
                        self.consume_digits(|b| b.is_ascii_hexdigit());
                    }
                    let significand_end = self.pos;
                    if matches!(self.peek(), Some(b'p' | b'P')) {
                        is_float = true;
                        self.pos += 1;
                        if matches!(self.peek(), Some(b'+' | b'-')) {
                            self.pos += 1;
                        }
                        let exp_start = self.pos;
                        self.consume_digits(|b| b.is_ascii_digit());
                        if self.pos == exp_start {
                            self.error_with_help(
                                start,
                                self.pos,
                                "malformed floating-point literal",
                                "provide one or more exponent digits after `p`/`P`, e.g., `0x1.0p2`",
                            );
                        }
                    } else if is_float {
                        self.error_with_help(
                            start,
                            self.pos,
                            "malformed floating-point literal: hex float requires binary exponent 'p'",
                            "add a binary exponent (`p`/`P`) to hexadecimal floating-point literals, e.g., `0x1.0p0`",
                        );
                    }
                    if is_float && !self.version.supports_generics() {
                        self.version_error_with_help(
                            start,
                            self.pos,
                            format!("hexadecimal floating-point literals are not supported in -source {}", self.version),
                            "compile with `-source 5` or higher",
                        );
                    }
                    if significand_end == digit_start
                        || (significand_end == digit_start + 1
                            && self.bytes.get(digit_start) == Some(&b'.'))
                    {
                        self.error_with_help(
                            start,
                            self.pos,
                            "hexadecimal numbers must contain at least one hexadecimal digit",
                            "add one or more hexadecimal digits (`0-9`, `a-f`, `A-F`) after `0x`",
                        );
                    }
                }
                Some(b'b' | b'B') => {
                    self.pos += 2;
                    let digit_start = self.pos;
                    self.consume_digits(|b| b == b'0' || b == b'1');
                    if self.pos == digit_start {
                        self.error_with_help(
                            start,
                            self.pos,
                            "binary numbers must contain at least one binary digit",
                            "add one or more binary digits (`0` or `1`) after `0b`",
                        );
                    }
                    if !self.version.supports_java7_features() {
                        self.version_error_with_help(
                            start,
                            self.pos,
                            format!(
                                "binary literals are not supported in -source {} (use -source 7 or higher)",
                                self.version
                            ),
                            "compile with `--release 7` or `-source 7` (or higher)",
                        );
                    }
                }
                _ => {
                    self.lex_decimal_number(&mut is_float);
                }
            }
        } else {
            self.lex_decimal_number(&mut is_float);
        }

        // Suffixes: `f`/`F`/`d`/`D` (float/double) or `l`/`L` (long)
        if !is_float && !is_hex && matches!(self.peek(), Some(b'f' | b'F' | b'd' | b'D')) {
            is_float = true;
            self.pos += 1;
        } else if (is_float && matches!(self.peek(), Some(b'f' | b'F' | b'd' | b'D')))
            || (!is_float && matches!(self.peek(), Some(b'l' | b'L')))
        {
            self.pos += 1;
        }

        let lexeme = self.text.get(start..self.pos).unwrap_or("");
        if lexeme.contains('_') {
            if !self.version.supports_java7_features() {
                self.version_error_with_help(
                    start,
                    self.pos,
                    format!(
                        "underscores in literals are not supported in -source {} (use -source 7 or higher)",
                        self.version
                    ),
                    "compile with `--release 7` or `-source 7` (or higher)",
                );
            }
            if has_illegal_underscore(lexeme, is_hex, is_float) {
                self.error_with_help(
                    start,
                    self.pos,
                    "illegal underscore",
                    "underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes",
                );
            }
        }

        self.push_token(
            if is_float {
                TokenKind::FloatLiteral
            } else {
                TokenKind::IntLiteral
            },
            start,
            self.pos,
        );
    }

    fn lex_decimal_number(&mut self, is_float: &mut bool) {
        let start = self.pos;
        if self.peek() == Some(b'.') {
            *is_float = true;
            self.pos += 1;
            self.consume_digits(|b| b.is_ascii_digit());
        } else {
            self.consume_digits(|b| b.is_ascii_digit());
            if self.peek() == Some(b'.') {
                // `1..` or `1.foo`? In Java `1.` IS a double literal EXCEPT before identifier start?
                // Actually in Java `1.toString()` is illegal; `1.` is ALWAYS a floating-point literal!
                *is_float = true;
                self.pos += 1;
                self.consume_digits(|b| b.is_ascii_digit());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            *is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            self.consume_digits(|b| b.is_ascii_digit());
            if self.pos == exp_start {
                self.error_with_help(
                    start,
                    self.pos,
                    "malformed floating-point literal",
                    "provide one or more exponent digits after `e`/`E`, e.g., `1e10`",
                );
            }
        }
    }

    fn consume_digits(&mut self, pred: impl Fn(u8) -> bool) {
        while let Some(b) = self.peek() {
            if pred(b) || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn lex_char(&mut self) {
        let start = self.pos;
        self.pos += 1; // opening `'`
        let mut closed = false;
        while let Some(b) = self.peek() {
            match b {
                b'\'' => {
                    self.pos += 1;
                    closed = true;
                    break;
                }
                b'\n' | b'\r' => break,
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() && !matches!(self.peek(), Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        if !closed {
            self.error_with_help(
                start,
                self.pos,
                "unclosed character literal",
                "close the character literal with `'` on the same line",
            );
        }
        self.push_token(TokenKind::CharLiteral, start, self.pos);
    }

    fn lex_string(&mut self) {
        let start = self.pos;
        self.pos += 1; // opening `"`
        let mut closed = false;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    closed = true;
                    break;
                }
                b'\n' | b'\r' => break,
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() && !matches!(self.peek(), Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        if !closed {
            self.error_with_help(
                start,
                self.pos,
                "unclosed string literal",
                "close the string literal with `\"` on the same line, or use a text block (`\"\"\"...\"\"\"`) for multi-line strings",
            );
        }
        self.push_token(TokenKind::StringLiteral, start, self.pos);
    }

    fn lex_text_block(&mut self) {
        let start = self.pos;
        self.pos += 3; // opening `"""`
        // JLS §3.10.6: opening delimiter must be followed by optional whitespace and a line terminator.
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\x0C')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'\r') {
            self.pos += 1;
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        } else {
            self.error_with_help(
                start,
                self.pos,
                "illegal text block open delimiter sequence, missing line terminator",
                "start the text block content on a new line immediately after `\"\"\"`",
            );
        }

        if !self.version.supports_text_blocks() {
            self.version_error_with_help(
                start,
                self.pos,
                format!(
                    "text blocks are not supported in -source {} (use -source 15 or higher)",
                    self.version
                ),
                "compile with `--release 15` or `-source 15` (or higher)",
            );
        }

        let mut closed = false;
        while self.pos < self.bytes.len() {
            match self.peek() {
                Some(b'\\') => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        if self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n') {
                            self.pos += 2;
                        } else {
                            self.pos += 1;
                        }
                    }
                }
                Some(b'"') if self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') => {
                    self.pos += 3;
                    closed = true;
                    break;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        if !closed {
            self.error_with_help(
                start,
                self.pos,
                "unclosed text block",
                "close the text block with `\"\"\"`",
            );
        }
        self.push_token(TokenKind::TextBlock, start, self.pos);
    }
}

/// Validate JLS §3.10.1/§3.10.2 underscore placement rules in numeric literals.
fn has_illegal_underscore(lexeme: &str, is_hex: bool, is_float: bool) -> bool {
    let bytes = lexeme.as_bytes();
    if bytes.first() == Some(&b'_') || bytes.last() == Some(&b'_') {
        return true;
    }
    let has_suffix = if is_float {
        matches!(bytes.last(), Some(b'f' | b'F' | b'd' | b'D'))
    } else {
        matches!(bytes.last(), Some(b'l' | b'L'))
    };
    let body = if has_suffix {
        let end = bytes.len().saturating_sub(1);
        bytes.get(..end).unwrap_or(bytes)
    } else {
        bytes
    };
    if body.last() == Some(&b'_') {
        return true;
    }
    let is_bin =
        !is_hex && bytes.first() == Some(&b'0') && matches!(bytes.get(1), Some(b'b' | b'B'));
    for (idx, &b) in body.iter().enumerate() {
        if b == b'_' {
            let prev = idx.checked_sub(1).and_then(|p| body.get(p).copied());
            let next = body.get(idx + 1).copied();
            let bad_prev = match prev {
                None | Some(b'.' | b'+' | b'-') => true,
                Some(b'x' | b'X') => is_hex && idx == 2,
                Some(b'b' | b'B') => is_bin && idx == 2,
                Some(b'p' | b'P') => is_hex,
                Some(b'e' | b'E') => !is_hex,
                _ => false,
            };
            let bad_next = match next {
                None | Some(b'.' | b'+' | b'-') => true,
                Some(b'p' | b'P') => is_hex,
                Some(b'e' | b'E') => !is_hex,
                _ => false,
            };
            if bad_prev || bad_next {
                return true;
            }
        }
    }
    false
}

/// Return `true` if `ch` is a valid Java identifier start character (JLS §3.8).
#[must_use]
pub fn is_java_ident_start(ch: char) -> bool {
    if ch.is_ascii() {
        ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
    } else {
        matches!(
            CodePointMapData::<Category>::new().get(ch),
            Category::UppercaseLetter
                | Category::LowercaseLetter
                | Category::TitlecaseLetter
                | Category::ModifierLetter
                | Category::OtherLetter
                | Category::LetterNumber
                | Category::CurrencySymbol
                | Category::ConnectorPunctuation
        )
    }
}

/// Return `true` if `ch` is a valid Java identifier part character (JLS section 3.8).
#[must_use]
pub fn is_java_ident_part(ch: char) -> bool {
    is_java_ident_start(ch)
        || ch.is_ascii_digit()
        || is_ignorable_ident_char(ch)
        || (!ch.is_ascii()
            && matches!(
                CodePointMapData::<Category>::new().get(ch),
                Category::DecimalNumber | Category::SpacingMark | Category::NonspacingMark
            ))
}

fn is_ignorable_ident_char(ch: char) -> bool {
    matches!(ch as u32, 0..=8 | 14..=27 | 127..=159)
        || (!ch.is_ascii() && CodePointMapData::<Category>::new().get(ch) == Category::Format)
}

/// Decode a Java string literal lexeme (`"..."`) into its runtime string value.
///
/// # Errors
///
/// Returns an error message string if an escape sequence is illegal.
pub fn decode_string_literal(raw: &str, version: SourceVersion) -> Result<String, String> {
    String::from_utf16(&decode_string_literal_units(raw, version)?)
        .map_err(|_| "unpaired surrogate in Rust string".to_string())
}

pub(crate) fn decode_string_literal_units(
    raw: &str,
    version: SourceVersion,
) -> Result<Vec<u16>, String> {
    decode_string_literal_units_with_surrogates(raw, 0, &[], version)
}

pub(crate) fn decode_string_literal_units_with_surrogates(
    raw: &str,
    base_offset: u32,
    surrogates: &[(u32, u16)],
    version: SourceVersion,
) -> Result<Vec<u16>, String> {
    let (inner, inner_offset) = match raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(s) => (s, base_offset.saturating_add(1)),
        None => (raw, base_offset),
    };
    decode_escapes_with_surrogates(inner, inner_offset, surrogates, false, version)
}

/// Decode a Java character literal lexeme (`'...'`) into a UTF-16 code unit (`u16`).
///
/// # Errors
///
/// Returns an error message string if the literal is empty, too long, or contains an illegal escape.
pub fn decode_char_literal(raw: &str, version: SourceVersion) -> Result<u16, String> {
    decode_char_literal_with_surrogates(raw, 0, &[], version)
}

pub(crate) fn decode_char_literal_with_surrogates(
    raw: &str,
    base_offset: u32,
    surrogates: &[(u32, u16)],
    version: SourceVersion,
) -> Result<u16, String> {
    let (inner, inner_offset) = match raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Some(s) => (s, base_offset.saturating_add(1)),
        None => (raw, base_offset),
    };
    if inner.is_empty() {
        return Err("empty character literal".to_string());
    }
    let decoded = decode_escapes_with_surrogates(inner, inner_offset, surrogates, false, version)?;
    let mut utf16 = decoded.into_iter();
    let Some(first) = utf16.next() else {
        return Err("empty character literal".to_string());
    };
    if utf16.next().is_some() {
        return Err("unclosed character literal".to_string());
    }
    Ok(first)
}

/// Decode a Java 15+ text block (`"""..."""`) according to JLS §3.10.6:
/// 1. Normalize line terminators (`\r\n` and `\r` -> `\n`).
/// 2. Strip incidental leading whitespace based on minimum indentation of non-blank lines and closing delimiter.
/// 3. Strip trailing horizontal whitespace on each line.
/// 4. Process escape sequences (including `\<LF>` line continuation and `\s`).
///
/// # Errors
///
/// Returns an error message string if an escape sequence is illegal.
pub fn decode_text_block(raw: &str, version: SourceVersion) -> Result<String, String> {
    String::from_utf16(&decode_text_block_units(raw, version)?)
        .map_err(|_| "unpaired surrogate in Rust string".to_string())
}

// String.stripIndent uses Character.isWhitespace. Rust's is_whitespace
// also matches non-breaking spaces and NEL and omits the IS separators.
fn java_whitespace(c: char) -> bool {
    matches!(c, '\u{1c}'..='\u{1f}')
        || (c.is_whitespace() && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}'))
}

pub(crate) fn decode_text_block_units(
    raw: &str,
    version: SourceVersion,
) -> Result<Vec<u16>, String> {
    decode_text_block_units_with_surrogates(raw, 0, &[], version)
}

pub(crate) fn decode_text_block_units_with_surrogates(
    raw: &str,
    base_offset: u32,
    surrogates: &[(u32, u16)],
    version: SourceVersion,
) -> Result<Vec<u16>, String> {
    let (body, body_offset) = match raw
        .strip_prefix("\"\"\"")
        .and_then(|s| s.strip_suffix("\"\"\""))
    {
        Some(s) => (s, base_offset.saturating_add(3)),
        None => (raw, base_offset),
    };

    // Strip opening line whitespace and line terminator.
    let bytes = body.as_bytes();
    let mut start = 0usize;
    while matches!(bytes.get(start), Some(b' ' | b'\t' | b'\x0C')) {
        start += 1;
    }
    if bytes.get(start) == Some(&b'\r') {
        start += 1;
        if bytes.get(start) == Some(&b'\n') {
            start += 1;
        }
    } else if bytes.get(start) == Some(&b'\n') {
        start += 1;
    }
    let content = body.get(start..).unwrap_or("");
    let content_offset = body_offset.saturating_add(u32::try_from(start).unwrap_or(u32::MAX));

    // Step 1: Normalize line terminators, remapping any isolated surrogate byte offsets.
    let mut normalized = String::with_capacity(content.len());
    let mut norm_surrogates = Vec::new();
    let mut sur_idx = 0usize;
    let mut chars = content.char_indices().peekable();
    while let Some((byte_idx, ch)) = chars.next() {
        if !surrogates.is_empty() {
            let abs = content_offset.saturating_add(u32::try_from(byte_idx).unwrap_or(u32::MAX));
            while surrogates.get(sur_idx).is_some_and(|&(off, _)| off < abs) {
                sur_idx += 1;
            }
            if let Some(&(off, unit)) = surrogates.get(sur_idx)
                && off == abs
            {
                norm_surrogates.push((u32::try_from(normalized.len()).unwrap_or(u32::MAX), unit));
                sur_idx += 1;
            }
        }
        if ch == '\r' {
            if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                let _ = chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(ch);
        }
    }

    // Step 2: Determine common incidental indentation.
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut min_indent = usize::MAX;
    for (idx, line) in lines.iter().enumerate() {
        let is_last = idx + 1 == lines.len();
        let is_blank = line.chars().all(java_whitespace);
        if !is_blank || is_last {
            let indent = line.chars().take_while(|&c| java_whitespace(c)).count();
            min_indent = min_indent.min(indent);
        }
    }
    if min_indent == usize::MAX {
        min_indent = 0;
    }

    // Step 3: Remove common indent and trailing whitespace on each line, remapping surrogates.
    let mut stripped = String::with_capacity(normalized.len());
    let mut stripped_surrogates = Vec::new();
    let mut norm_line_start = 0usize;
    let mut norm_sur_idx = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            stripped.push('\n');
        }
        let is_blank = line.chars().all(java_whitespace);
        if !is_blank {
            let cut = line
                .char_indices()
                .nth(min_indent)
                .map_or(line.len(), |(b, _)| b);
            let after_indent = line.get(cut..).unwrap_or("");
            let trimmed = after_indent.trim_end_matches(java_whitespace);
            if !norm_surrogates.is_empty() {
                let keep_start = norm_line_start + cut;
                let keep_end = keep_start + trimmed.len();
                let stripped_base = stripped.len();
                while let Some(&(off, unit)) = norm_surrogates.get(norm_sur_idx) {
                    let off_usize = off as usize;
                    if off_usize < keep_start {
                        norm_sur_idx += 1;
                    } else if off_usize < keep_end {
                        let new_off = stripped_base + (off_usize - keep_start);
                        stripped_surrogates
                            .push((u32::try_from(new_off).unwrap_or(u32::MAX), unit));
                        norm_sur_idx += 1;
                    } else {
                        break;
                    }
                }
            }
            stripped.push_str(trimmed);
        }
        norm_line_start += line.len() + 1;
    }

    // Step 4: Interpret escapes.
    decode_escapes_with_surrogates(&stripped, 0, &stripped_surrogates, true, version)
}

fn decode_escapes_with_surrogates(
    input: &str,
    base_offset: u32,
    surrogates: &[(u32, u16)],
    text_block: bool,
    version: SourceVersion,
) -> Result<Vec<u16>, String> {
    let mut out = Vec::with_capacity(input.len());
    let mut sur_idx = 0usize;
    let mut surrogate_at = |byte_idx: usize| -> Option<u16> {
        if surrogates.is_empty() {
            return None;
        }
        let abs = base_offset.saturating_add(u32::try_from(byte_idx).unwrap_or(u32::MAX));
        while surrogates.get(sur_idx).is_some_and(|&(off, _)| off < abs) {
            sur_idx += 1;
        }
        if let Some(&(off, unit)) = surrogates.get(sur_idx)
            && off == abs
        {
            sur_idx += 1;
            return Some(unit);
        }
        None
    };

    let mut chars = input.char_indices().peekable();
    while let Some((byte_idx, ch)) = chars.next() {
        if ch != '\\' {
            if let Some(unit) = surrogate_at(byte_idx) {
                out.push(unit);
            } else {
                out.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            }
            continue;
        }
        let Some((esc_idx, esc)) = chars.next() else {
            return Err("illegal escape character".to_string());
        };
        if let Some(unit) = surrogate_at(esc_idx) {
            return Err(format!("illegal escape character: '\\u{unit:04X}'"));
        }
        match esc {
            'b' => out.push(u16::from(b'\x08')),
            't' => out.push(u16::from(b'\t')),
            'n' => out.push(u16::from(b'\n')),
            'f' => out.push(u16::from(b'\x0C')),
            'r' => out.push(u16::from(b'\r')),
            '"' => out.push(u16::from(b'"')),
            '\'' => out.push(u16::from(b'\'')),
            '\\' => out.push(u16::from(b'\\')),
            's' => {
                if !version.supports_text_blocks() {
                    return Err(format!(
                        "escape sequence '\\s' is not supported in -source {version}"
                    ));
                }
                out.push(u16::from(b' '));
            }
            '\n' if text_block => {
                // Line continuation in text block: omit both `\` and `\n`.
            }
            '0'..='7' => {
                let mut val = u32::from(esc as u8 - b'0');
                let max_extra = if esc <= '3' { 2 } else { 1 };
                for _ in 0..max_extra {
                    if let Some(&(_, next)) = chars.peek()
                        && ('0'..='7').contains(&next)
                    {
                        let _ = chars.next();
                        val = (val << 3) | u32::from(next as u8 - b'0');
                    } else {
                        break;
                    }
                }
                if let Some(c) = char::from_u32(val) {
                    out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
                }
            }
            other => {
                return Err(format!("illegal escape character: '\\{other}'"));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lex_basic_and_unicode_escape() {
        let mut diags = DiagnosticBag::new();
        let src = "public class Main { int \\u0078 = 0b1010_0101; }";
        let stream = lex(FileId(0), src, SourceVersion::Java25, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.items());
        let texts: Vec<&str> = stream
            .tokens
            .iter()
            .filter(|t| t.kind != TokenKind::Eof)
            .map(|t| stream.text(*t, src))
            .collect();
        assert_eq!(
            texts,
            vec![
                "public",
                "class",
                "Main",
                "{",
                "int",
                "x",
                "=",
                "0b1010_0101",
                ";",
                "}"
            ]
        );
    }

    #[test]
    fn test_decode_text_block() {
        let raw = "\"\"\"\n        hello\n          world\\s\n        \"\"\"";
        let decoded = decode_text_block(raw, SourceVersion::Java25).expect("text block");
        assert_eq!(decoded, "hello\n  world \n");
    }

    #[test]
    fn test_version_keywords() {
        let mut d13 = DiagnosticBag::new();
        let s13 = lex(
            FileId(0),
            "int assert = 1; int enum = 2;",
            SourceVersion::Java1_3,
            &mut d13,
        );
        assert_eq!(s13.tokens[1].kind, TokenKind::Ident);
        assert_eq!(s13.tokens[6].kind, TokenKind::Ident);

        let mut d8 = DiagnosticBag::new();
        let s8 = lex(FileId(0), "int _ = 1;", SourceVersion::Java8, &mut d8);
        assert_eq!(s8.tokens[1].kind, TokenKind::Ident);

        let mut d25 = DiagnosticBag::new();
        let s25 = lex(FileId(0), "int _ = 1;", SourceVersion::Java25, &mut d25);
        assert_eq!(s25.tokens[1].kind, TokenKind::KwUnderscore);
    }

    #[test]
    fn test_unicode_escape_backslash_parity_jls_3_3() {
        // After `\u005c`, backslash count resets to 0; `\\u000a` has 1 raw `\` before `\u` (odd -> NOT translated).
        let mut d1 = DiagnosticBag::new();
        let s1 = lex(
            FileId(0),
            r"// \u005c\\u000a class X {}",
            SourceVersion::Java25,
            &mut d1,
        );
        assert!(!d1.has_errors(), "{:?}", d1.items());
        assert_eq!(s1.tokens.len(), 1);
        assert_eq!(s1.tokens[0].kind, TokenKind::Eof);

        // After `\u005c`, `\\\u000a` has 2 raw `\` before `\u` (even -> translated into newline!).
        let mut d2 = DiagnosticBag::new();
        let s2 = lex(
            FileId(0),
            r"// \u005c\\\u000a class X {}",
            SourceVersion::Java25,
            &mut d2,
        );
        assert!(!d2.has_errors(), "{:?}", d2.items());
        let kinds: Vec<TokenKind> = s2.tokens.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::KwClass,
                TokenKind::Ident,
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_isolated_surrogates_out_of_band_no_sentinel_collision() {
        let decode_first_str = |src: &str| -> Result<Vec<u16>, String> {
            let mut diags = DiagnosticBag::new();
            let stream = lex(FileId(0), src, SourceVersion::Java25, &mut diags);
            assert!(!diags.has_errors(), "{:?}", diags.items());
            let raw = stream.text_at(0, src);
            let (base, surs) = match stream.decoded_range_at(0) {
                Some(r) => (r.start, stream.surrogates_in(r)),
                None => (0, &[][..]),
            };
            decode_string_literal_units_with_surrogates(raw, base, surs, SourceVersion::Java25)
        };

        assert_eq!(
            decode_first_str(r#""\uD800""#).expect("isolated"),
            vec![0xD800]
        );
        assert_eq!(decode_first_str(r#""\uFFFD""#).expect("fffd"), vec![0xFFFD]);
        assert_eq!(
            decode_first_str(r#""\uFFFD\uD800""#).expect("both"),
            vec![0xFFFD, 0xD800]
        );
        assert!(decode_first_str(r#""\u005cuD800""#).is_err());
        assert!(decode_first_str(r#""\u005c\uD800""#).is_err());

        // Char literal with isolated surrogate succeeds; escaped variants fail.
        let mut diags = DiagnosticBag::new();
        let src = r"'\uD800'";
        let stream = lex(FileId(0), src, SourceVersion::Java25, &mut diags);
        let range = stream.decoded_range_at(0).expect("decoded");
        assert_eq!(
            decode_char_literal_with_surrogates(
                stream.text_at(0, src),
                range.start,
                stream.surrogates_in(range),
                SourceVersion::Java25
            ),
            Ok(0xD800)
        );

        // Text block with isolated surrogate and CRLF + indent stripping succeeds.
        let mut tb_diags = DiagnosticBag::new();
        let tb_src = "\"\"\"\r\n    a\\uD800b  \r\n    \"\"\"";
        let tb_stream = lex(FileId(0), tb_src, SourceVersion::Java25, &mut tb_diags);
        let tb_range = tb_stream.decoded_range_at(0).expect("decoded");
        assert_eq!(
            decode_text_block_units_with_surrogates(
                tb_stream.text_at(0, tb_src),
                tb_range.start,
                tb_stream.surrogates_in(tb_range),
                SourceVersion::Java25
            ),
            Ok(vec![
                u16::from(b'a'),
                0xD800,
                u16::from(b'b'),
                u16::from(b'\n')
            ])
        );
    }

    #[test]
    fn test_unclosed_string_and_char_do_not_swallow_newline_after_backslash() {
        for src in ["\"abc\\\nint x = 1;", "'\\\nint x = 1;"] {
            let mut diags = DiagnosticBag::new();
            let stream = lex(FileId(0), src, SourceVersion::Java25, &mut diags);
            assert!(diags.has_errors());
            let kinds: Vec<TokenKind> = stream.tokens.iter().map(|t| t.kind).collect();
            assert_eq!(
                kinds.get(1..),
                Some(
                    &[
                        TokenKind::KwInt,
                        TokenKind::Ident,
                        TokenKind::Eq,
                        TokenKind::IntLiteral,
                        TokenKind::Semi,
                        TokenKind::Eof,
                    ][..]
                ),
                "source={src:?}, kinds={kinds:?}"
            );
        }
    }
}
