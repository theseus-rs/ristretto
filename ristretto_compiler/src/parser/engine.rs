use crate::ast::{
    Annotation, AnnotationArg, AnnotationValue, AstArena, CompilationUnit, CompilationUnitKind,
    ExprId, ExprKind, Ident, ImportDecl, ImportKind, MemberDecl, ModifierFlags, Modifiers,
    PackageDecl, QualifiedName, Stmt, StmtId, TypeDecl,
};
use crate::diagnostic::{
    Applicability, Diagnostic, DiagnosticBag, DiagnosticCode, Label, Suggestion,
};
use crate::lexer::{Token, TokenKind, TokenStream};
use crate::span::{FileId, Span, TextRange};
use crate::version::SourceVersion;

/// Parse a lexed [`TokenStream`] into a [`CompilationUnit`], recording syntax diagnostics into `diagnostics`.
#[must_use]
pub fn parse(
    file_id: FileId,
    source: &str,
    stream: &TokenStream,
    version: SourceVersion,
    diagnostics: &mut DiagnosticBag,
) -> CompilationUnit {
    let mut parser = Parser {
        file_id,
        source,
        stream,
        tokens: &stream.tokens,
        pos: 0,
        pending_gt: 0,
        pending_eq: false,
        nesting: 0,
        nesting_error: None,
        version,
        arena: AstArena::with_capacity(stream.tokens.len() / 8, stream.tokens.len() / 24),
        diagnostics,
        last_error_pos: usize::MAX,
    };
    let initial_errors = parser.diagnostics.items().len();
    let mut unit = parser.parse_compilation_unit();
    if let Some(span) = parser.nesting_error {
        // Don't pass a truncated tree on to recursive resolution and code generation.
        parser.diagnostics.truncate(initial_errors);
        parser.error_at_with_help(
            span,
            "source nesting is too deep",
            "reduce the nesting of declarations, types, annotations, patterns or initializers",
        );
        unit.kind = CompilationUnitKind::Ordinary(Vec::new());
        unit.arena = AstArena::default();
        unit.expr_count = 0;
        unit.package = None;
        unit.imports.clear();
    }
    unit
}

pub(crate) struct Parser<'a> {
    pub(crate) file_id: FileId,
    pub(crate) source: &'a str,
    pub(crate) stream: &'a TokenStream,
    pub(crate) tokens: &'a [Token],
    pub(crate) pos: usize,
    /// Virtual `>` tokens remaining after splitting `>>`, `>>>`, `>>=`, `>>>=`.
    pub(crate) pending_gt: u8,
    /// Virtual `=` token remaining after splitting `>=`, `>>=`, `>>>=`.
    pub(crate) pending_eq: bool,
    nesting: usize,
    nesting_error: Option<Span>,
    pub(crate) version: SourceVersion,
    pub(crate) arena: AstArena,
    pub(crate) diagnostics: &'a mut DiagnosticBag,
    pub(crate) last_error_pos: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Checkpoint {
    pos: usize,
    pending_gt: u8,
    pending_eq: bool,
    arena_cp: crate::ast::ArenaCheckpoint,
    diag_len: usize,
    last_error_pos: usize,
}

impl<'a> Parser<'a> {
    /// Bound recursively owned trees as well as the parser stack. Growing only the
    /// parser stack would still leave an unbounded recursive clone/drop in later passes.
    pub(super) fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> Option<T> {
        const MAX_NESTING: usize = 512;
        if self.nesting >= MAX_NESTING {
            self.nesting_error = Some(self.current_span());
            self.pos = self.tokens.len().saturating_sub(1);
            self.pending_gt = 0;
            self.pending_eq = false;
            return None;
        }
        self.nesting += 1;
        let result = crate::grow_stack(|| parse(self));
        self.nesting -= 1;
        Some(result)
    }

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pos: self.pos,
            pending_gt: self.pending_gt,
            pending_eq: self.pending_eq,
            arena_cp: self.arena.checkpoint(),
            diag_len: self.diagnostics.items().len(),
            last_error_pos: self.last_error_pos,
        }
    }

    pub(crate) fn restore(&mut self, cp: Checkpoint) {
        if self.nesting_error.is_some() {
            return;
        }
        self.pos = cp.pos;
        self.pending_gt = cp.pending_gt;
        self.pending_eq = cp.pending_eq;
        self.arena.restore(cp.arena_cp);
        self.last_error_pos = cp.last_error_pos;
        // Truncate any speculative diagnostics produced after the checkpoint.
        if self.diagnostics.items().len() > cp.diag_len {
            let mut items = std::mem::take(self.diagnostics).into_vec();
            items.truncate(cp.diag_len);
            self.diagnostics.extend(items);
        }
    }

    #[inline]
    pub(crate) fn alloc_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        self.arena.alloc_expr(kind, span)
    }

    #[inline]
    pub(crate) fn alloc_stmt(&mut self, stmt: Stmt) -> StmtId {
        self.arena.alloc_stmt(stmt)
    }

    #[inline]
    pub(crate) fn current_token(&self) -> Token {
        if self.pending_gt > 0 {
            let prev = self.prev_token();
            return Token {
                kind: TokenKind::Gt,
                range: prev.range,
            };
        }
        if self.pending_eq {
            let prev = self.prev_token();
            return Token {
                kind: TokenKind::Eq,
                range: prev.range,
            };
        }
        self.tokens.get(self.pos).copied().unwrap_or(Token {
            kind: TokenKind::Eof,
            range: TextRange::EMPTY,
        })
    }

    #[inline]
    pub(crate) fn current(&self) -> TokenKind {
        self.current_token().kind
    }

    #[inline]
    pub(crate) fn peek_kind(&self, offset: usize) -> TokenKind {
        if offset == 0 {
            return self.current();
        }
        let virtual_count = usize::from(self.pending_gt) + usize::from(self.pending_eq);
        if offset < virtual_count {
            if offset < usize::from(self.pending_gt) {
                return TokenKind::Gt;
            }
            return TokenKind::Eq;
        }
        let real_offset = offset - virtual_count;
        self.tokens
            .get(self.pos + real_offset)
            .map_or(TokenKind::Eof, |t| t.kind)
    }

    #[inline]
    pub(crate) fn peek_token(&self, offset: usize) -> Token {
        if offset == 0 {
            return self.current_token();
        }
        let virtual_count = usize::from(self.pending_gt) + usize::from(self.pending_eq);
        if offset < virtual_count {
            let prev = self.prev_token();
            let kind = if offset < usize::from(self.pending_gt) {
                TokenKind::Gt
            } else {
                TokenKind::Eq
            };
            return Token {
                kind,
                range: prev.range,
            };
        }
        let real_offset = offset - virtual_count;
        self.tokens
            .get(self.pos + real_offset)
            .copied()
            .unwrap_or(Token {
                kind: TokenKind::Eof,
                range: TextRange::EMPTY,
            })
    }

    #[inline]
    pub(crate) fn prev_token(&self) -> Token {
        self.pos
            .checked_sub(1)
            .and_then(|idx| self.tokens.get(idx).copied())
            .unwrap_or(Token {
                kind: TokenKind::Eof,
                range: TextRange::EMPTY,
            })
    }

    #[inline]
    pub(crate) fn current_span(&self) -> Span {
        Span::new(self.file_id, self.current_token().range)
    }

    #[inline]
    pub(crate) fn prev_span(&self) -> Span {
        Span::new(self.file_id, self.prev_token().range)
    }

    #[inline]
    pub(crate) fn token_text(&self, tok: Token) -> &'a str {
        self.stream.text(tok, self.source)
    }

    #[inline]
    pub(crate) fn current_text(&self) -> &'a str {
        if self.pending_gt > 0 {
            return ">";
        }
        if self.pending_eq {
            return "=";
        }
        self.stream.text_at(self.pos, self.source)
    }

    #[inline]
    pub(crate) fn is_contextual(&self, word: &str) -> bool {
        self.current() == TokenKind::Ident && self.current_text() == word
    }

    #[inline]
    pub(crate) fn peek_is_contextual(&self, offset: usize, word: &str) -> bool {
        if offset == 0 {
            return self.is_contextual(word);
        }
        let virtual_count = usize::from(self.pending_gt) + usize::from(self.pending_eq);
        if offset < virtual_count {
            return false;
        }
        let idx = self.pos + (offset - virtual_count);
        self.tokens
            .get(idx)
            .is_some_and(|tok| tok.kind == TokenKind::Ident)
            && self.stream.text_at(idx, self.source) == word
    }

    #[inline]
    pub(crate) fn at(&self, kind: TokenKind) -> bool {
        self.current() == kind
    }

    #[inline]
    pub(crate) fn at_eof(&self) -> bool {
        self.current() == TokenKind::Eof
    }

    #[inline]
    pub(crate) fn bump(&mut self) -> Token {
        if self.pending_gt > 0 {
            let tok = self.current_token();
            self.pending_gt -= 1;
            return tok;
        }
        if self.pending_eq {
            let tok = self.current_token();
            self.pending_eq = false;
            return tok;
        }
        let tok = self.current_token();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    #[inline]
    pub(crate) fn eat(&mut self, kind: TokenKind) -> bool {
        if self.at(kind) {
            let _ = self.bump();
            true
        } else {
            false
        }
    }

    /// Consume a closing `>` inside type arguments/parameters, splitting `>>`, `>>>`, `>=`, `>>=`, `>>>=`.
    pub(crate) fn eat_type_gt(&mut self) -> bool {
        if self.pending_gt > 0 {
            self.pending_gt -= 1;
            return true;
        }
        if self.pending_eq {
            return false;
        }
        match self.current() {
            TokenKind::Gt => {
                let _ = self.bump();
                true
            }
            TokenKind::GtGt => {
                let _ = self.bump();
                self.pending_gt = 1;
                true
            }
            TokenKind::GtGtGt => {
                let _ = self.bump();
                self.pending_gt = 2;
                true
            }
            TokenKind::GtEq => {
                let _ = self.bump();
                self.pending_eq = true;
                true
            }
            TokenKind::GtGtEq => {
                let _ = self.bump();
                self.pending_gt = 1;
                self.pending_eq = true;
                true
            }
            TokenKind::GtGtGtEq => {
                let _ = self.bump();
                self.pending_gt = 2;
                self.pending_eq = true;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn expect_type_gt(&mut self) -> bool {
        if self.eat_type_gt() {
            true
        } else {
            self.error_here_with_help("'>' expected", "close the generic type list with `>`");
            false
        }
    }

    pub(crate) fn expect(&mut self, kind: TokenKind) -> bool {
        if self.eat(kind) {
            true
        } else {
            if self.at(TokenKind::Invalid) {
                self.last_error_pos = self.pos;
                return false;
            }
            let msg = format!("{} expected", kind.description());
            let help = expected_token_help(kind);
            if kind == TokenKind::Semi && self.pos > 0 {
                if self.last_error_pos != self.pos {
                    self.last_error_pos = self.pos;
                    let prev_end = self.prev_span().range.end;
                    let span = Span::new(self.file_id, TextRange::new(prev_end, prev_end));
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::MISSING_SEMICOLON, span, msg)
                            .with_help(help)
                            .with_suggestion(Suggestion::new(
                                span,
                                ";",
                                "insert `;` here",
                                Applicability::MachineApplicable,
                            )),
                    );
                }
            } else {
                self.error_here_with_help(msg, help);
            }
            false
        }
    }

    pub(crate) fn expect_closing(&mut self, kind: TokenKind, open_span: Span) -> bool {
        if self.eat(kind) {
            true
        } else {
            if self.at(TokenKind::Invalid) {
                self.last_error_pos = self.pos;
                return false;
            }
            if self.last_error_pos != self.pos {
                self.last_error_pos = self.pos;
                let msg = format!("{} expected", kind.description());
                let help = expected_token_help(kind);
                let open_desc = match kind {
                    TokenKind::RBrace => "'{'",
                    TokenKind::RParen => "'('",
                    TokenKind::RBracket => "'['",
                    TokenKind::Gt => "'<'",
                    _ => "opening delimiter",
                };
                let mut diag =
                    Diagnostic::error(DiagnosticCode::UNCLOSED_DELIMITER, self.current_span(), msg)
                        .with_help(help);
                if !open_span.file.is_synthetic() && open_span != self.current_span() {
                    diag = diag.with_label(Label::secondary(
                        open_span,
                        format!("unclosed {open_desc} opened here"),
                    ));
                }
                self.diagnostics.push(diag);
            }
            false
        }
    }

    pub(crate) fn error_here_with_help(
        &mut self,
        message: impl Into<String>,
        help: impl Into<String>,
    ) {
        if self.at(TokenKind::Invalid) {
            // Lexer already emitted a LEX diagnostic for this invalid token.
            self.last_error_pos = self.pos;
            return;
        }
        if self.last_error_pos == self.pos {
            return;
        }
        self.last_error_pos = self.pos;
        self.diagnostics.push(
            Diagnostic::error(DiagnosticCode::SYNTAX, self.current_span(), message).with_help(help),
        );
    }

    /// Synchronize past stray tokens inside a block until a statement boundary, closing brace, or
    /// statement starter is reached (always advancing at least one token).
    pub(crate) fn sync_to_next_stmt(&mut self) {
        let _ = self.bump();
        while !self.at_eof() {
            match self.current() {
                TokenKind::Semi => {
                    let _ = self.bump();
                    break;
                }
                TokenKind::RBrace
                | TokenKind::LBrace
                | TokenKind::KwIf
                | TokenKind::KwFor
                | TokenKind::KwWhile
                | TokenKind::KwDo
                | TokenKind::KwSwitch
                | TokenKind::KwTry
                | TokenKind::KwReturn
                | TokenKind::KwThrow
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwSynchronized
                | TokenKind::KwAssert
                | TokenKind::KwCase
                | TokenKind::KwDefault => break,
                _ => {
                    let _ = self.bump();
                }
            }
        }
    }

    /// Synchronize past stray tokens inside a class/enum/interface body until a member boundary or
    /// closing brace is reached (always advancing at least one token).
    pub(crate) fn sync_to_next_member(&mut self) {
        let _ = self.bump();
        while !self.at_eof() {
            match self.current() {
                TokenKind::Semi => {
                    let _ = self.bump();
                    break;
                }
                TokenKind::RBrace
                | TokenKind::LBrace
                | TokenKind::At
                | TokenKind::KwPublic
                | TokenKind::KwProtected
                | TokenKind::KwPrivate
                | TokenKind::KwStatic
                | TokenKind::KwFinal
                | TokenKind::KwAbstract
                | TokenKind::KwSynchronized
                | TokenKind::KwNative
                | TokenKind::KwTransient
                | TokenKind::KwVolatile
                | TokenKind::KwDefault
                | TokenKind::KwVoid
                | TokenKind::KwClass
                | TokenKind::KwInterface
                | TokenKind::KwEnum => break,
                _ if self.is_contextual("record")
                    || self.is_contextual("sealed")
                    || self.is_contextual("non-sealed") =>
                {
                    break;
                }
                _ => {
                    let _ = self.bump();
                }
            }
        }
    }

    /// Synchronize past stray tokens inside a `switch` block until `case`, `default`, or `}`.
    pub(crate) fn sync_to_switch_label(&mut self) {
        let _ = self.bump();
        while !self.at_eof() {
            if matches!(
                self.current(),
                TokenKind::KwCase | TokenKind::KwDefault | TokenKind::RBrace
            ) {
                break;
            }
            let _ = self.bump();
        }
    }

    /// Synchronize past stray top-level tokens until the next type declaration starter or EOF.
    pub(crate) fn sync_to_next_top_level(&mut self) {
        let _ = self.bump();
        while !self.at_eof() {
            match self.current() {
                TokenKind::Semi => {
                    let _ = self.bump();
                    break;
                }
                TokenKind::At
                | TokenKind::KwImport
                | TokenKind::KwPublic
                | TokenKind::KwProtected
                | TokenKind::KwPrivate
                | TokenKind::KwAbstract
                | TokenKind::KwFinal
                | TokenKind::KwStrictfp
                | TokenKind::KwClass
                | TokenKind::KwInterface
                | TokenKind::KwEnum => break,
                _ if self.is_contextual("record")
                    || self.is_contextual("sealed")
                    || self.is_contextual("non-sealed") =>
                {
                    break;
                }
                _ => {
                    let _ = self.bump();
                }
            }
        }
    }

    /// Recover from malformed tokens in a class/interface/enum/record header (`extends`/`implements`/`permits`)
    /// by scanning up to the body's opening `{` without skipping across a new top-level declaration or `}`.
    pub(crate) fn recover_class_body_open(&mut self) {
        const MAX_HEADER_SKIP: usize = 32;
        if self.at(TokenKind::LBrace) || self.at_eof() {
            return;
        }
        // Only scan forward when a syntax error was already reported in the header or when the
        // unexpected token clearly belongs to a malformed header before `{`.
        let mut look = 0usize;
        let mut found_brace = false;
        while look < MAX_HEADER_SKIP {
            match self.peek_kind(look) {
                TokenKind::LBrace => {
                    found_brace = true;
                    break;
                }
                TokenKind::Eof
                | TokenKind::RBrace
                | TokenKind::Semi
                | TokenKind::KwClass
                | TokenKind::KwInterface
                | TokenKind::KwEnum => break,
                _ => look += 1,
            }
        }
        if found_brace && look > 0 {
            if self.last_error_pos != self.pos {
                self.error_here_with_help(
                    "'{' expected",
                    "check the type header before the opening `{`",
                );
            }
            for _ in 0..look {
                let _ = self.bump();
            }
        }
    }

    pub(crate) fn error_at_with_help(
        &mut self,
        span: Span,
        message: impl Into<String>,
        help: impl Into<String>,
    ) {
        self.diagnostics
            .push(Diagnostic::error(DiagnosticCode::SYNTAX, span, message).with_help(help));
    }

    pub(crate) fn version_error(&mut self, span: Span, feature: &str, min_version: &str) {
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::VERSION,
                span,
                format!(
                    "{feature} not supported in -source {} (use -source {min_version} or higher)",
                    self.version
                ),
            )
            .with_help(format!(
                "compile with `--release {min_version}` or `-source {min_version}` (or higher)"
            )),
        );
    }

    pub(crate) fn parse_ident(&mut self) -> Ident {
        if self.at(TokenKind::Ident) {
            let tok = self.bump();
            Ident::new(self.token_text(tok), Span::new(self.file_id, tok.range))
        } else {
            let span = self.current_span();
            self.error_here_with_help("identifier expected", "provide a valid Java identifier");
            Ident::new("<error>", span)
        }
    }

    /// Parse an identifier or `_` (for unnamed variables/parameters in Java 22+).
    pub(crate) fn parse_ident_or_underscore(&mut self) -> Ident {
        if self.at(TokenKind::Ident) {
            let tok = self.bump();
            Ident::new(self.token_text(tok), Span::new(self.file_id, tok.range))
        } else if self.at(TokenKind::KwUnderscore) {
            let tok = self.bump();
            let span = Span::new(self.file_id, tok.range);
            if !self.version.supports_unnamed_variables() {
                self.error_at_with_help(
                    span,
                    "as of release 9, '_' is a keyword, and may not be used as an identifier",
                    "rename this identifier, or compile with `--release 22` or higher to use `_` for unnamed variables",
                );
            }
            Ident::new("_", span)
        } else {
            let span = self.current_span();
            self.error_here_with_help("identifier expected", "provide a valid Java identifier");
            Ident::new("<error>", span)
        }
    }

    pub(crate) fn parse_qualified_name(&mut self) -> QualifiedName {
        let first = self.parse_ident();
        let start = first.span;
        let mut end = start;
        let mut parts = vec![first];
        while self.at(TokenKind::Dot) && self.peek_kind(1) == TokenKind::Ident {
            let _ = self.bump(); // `.`
            let seg = self.parse_ident();
            end = seg.span;
            parts.push(seg);
        }
        QualifiedName {
            parts,
            span: start.merge(end),
        }
    }

    pub(crate) fn parse_annotations(&mut self) -> Vec<Annotation> {
        let mut anns = Vec::new();
        while self.at(TokenKind::At) && self.peek_kind(1) != TokenKind::KwInterface {
            anns.push(self.parse_annotation());
        }
        anns
    }

    pub(crate) fn parse_annotation(&mut self) -> Annotation {
        let start = self.current_span();
        let _ = self.expect(TokenKind::At);
        if !self.version.supports_generics() {
            self.version_error(start, "annotations", "5");
        }
        let name = self.parse_qualified_name();
        let mut args = Vec::new();
        let end = if self.eat(TokenKind::LParen) {
            if !self.at(TokenKind::RParen) {
                loop {
                    if self.at_eof() || self.at(TokenKind::RParen) {
                        break;
                    }
                    if self.at(TokenKind::Ident) && self.peek_kind(1) == TokenKind::Eq {
                        let key = self.parse_ident();
                        let _ = self.bump(); // `=`
                        let val = self.parse_annotation_value();
                        let arg_span = key.span.merge(self.prev_span());
                        args.push(AnnotationArg {
                            name: Some(key),
                            value: val,
                            span: arg_span,
                        });
                    } else {
                        let arg_start = self.current_span();
                        let val = self.parse_annotation_value();
                        let arg_span = arg_start.merge(self.prev_span());
                        args.push(AnnotationArg {
                            name: None,
                            value: val,
                            span: arg_span,
                        });
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                    if self.at(TokenKind::RParen) {
                        self.error_here_with_help(
                            "annotation value expected",
                            "remove the trailing comma",
                        );
                        break;
                    }
                }
                if args.len() > 1 {
                    for arg in &args {
                        if arg.name.is_none() {
                            self.error_at_with_help(
                                arg.span,
                                "annotation values must be of the form 'name=value'",
                                "name each element when supplying multiple values",
                            );
                        }
                    }
                }
            }
            let _ = self.expect(TokenKind::RParen);
            self.prev_span()
        } else {
            name.span
        };
        Annotation {
            name,
            args,
            span: start.merge(end),
        }
    }

    pub(crate) fn parse_annotation_value(&mut self) -> AnnotationValue {
        self.nested(Self::parse_annotation_value_inner)
            .unwrap_or_else(|| AnnotationValue::Array(Vec::new(), self.current_span()))
    }

    fn parse_annotation_value_inner(&mut self) -> AnnotationValue {
        if self.at(TokenKind::At) {
            AnnotationValue::Annotation(self.parse_annotation())
        } else if self.at(TokenKind::LBrace) {
            let start = self.current_span();
            let _ = self.bump();
            let mut items = Vec::new();
            while !self.at(TokenKind::RBrace) && !self.at_eof() {
                items.push(self.parse_annotation_value());
                if !self.eat(TokenKind::Comma) {
                    break;
                }
            }
            let _ = self.expect(TokenKind::RBrace);
            AnnotationValue::Array(items, start.merge(self.prev_span()))
        } else {
            AnnotationValue::Expr(self.parse_conditional_expr())
        }
    }

    pub(crate) fn parse_modifiers(&mut self) -> Modifiers {
        self.parse_modifiers_inner(false)
    }

    pub(super) fn parse_variable_modifiers(&mut self) -> Modifiers {
        self.parse_modifiers_inner(true)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Dispatches all Java declaration modifiers and contextual keywords"
    )]
    fn parse_modifiers_inner(&mut self, variable: bool) -> Modifiers {
        let start = self.current_span();
        let mut flags = ModifierFlags::EMPTY;
        let mut annotations = Vec::new();
        let mut has_any = false;

        loop {
            let token = self.current_token();
            match token.kind {
                TokenKind::At if self.peek_kind(1) != TokenKind::KwInterface => {
                    has_any = true;
                    annotations.push(self.parse_annotation());
                }
                TokenKind::KwPublic => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::PUBLIC, "public");
                }
                TokenKind::KwProtected => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::PROTECTED, "protected");
                }
                TokenKind::KwPrivate => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::PRIVATE, "private");
                }
                TokenKind::KwStatic => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::STATIC, "static");
                }
                TokenKind::KwFinal => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::FINAL, "final");
                }
                TokenKind::KwAbstract => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::ABSTRACT, "abstract");
                }
                TokenKind::KwSynchronized => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::SYNCHRONIZED, "synchronized");
                }
                TokenKind::KwNative => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::NATIVE, "native");
                }
                TokenKind::KwStrictfp => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::STRICTFP, "strictfp");
                }
                TokenKind::KwTransient => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::TRANSIENT, "transient");
                }
                TokenKind::KwVolatile => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::VOLATILE, "volatile");
                }
                TokenKind::KwDefault => {
                    has_any = true;
                    self.add_modifier(&mut flags, ModifierFlags::DEFAULT, "default");
                }
                TokenKind::Ident
                    if self.is_contextual("sealed") && self.is_sealed_modifier_pos() =>
                {
                    has_any = true;
                    let span = self.current_span();
                    if !self.version.supports_sealed_classes() {
                        self.version_error(span, "sealed classes", "17");
                    }
                    self.add_modifier(&mut flags, ModifierFlags::SEALED, "sealed");
                }
                TokenKind::Ident if self.is_non_sealed_at(0) => {
                    has_any = true;
                    let span = self.current_span();
                    let _ = self.bump();
                    let _ = self.bump();
                    let _ = self.bump();
                    let full = span.merge(self.prev_span());
                    if !self.version.supports_sealed_classes() {
                        self.version_error(full, "sealed classes", "17");
                    }
                    if flags.insert(ModifierFlags::NON_SEALED) {
                        let remove_span = self.span_with_trailing_space(full);
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::SYNTAX,
                                full,
                                "repeated modifier 'non-sealed'",
                            )
                            .with_help("remove the duplicate `non-sealed` modifier")
                            .with_suggestion(Suggestion::new(
                                remove_span,
                                "",
                                "remove duplicate `non-sealed` modifier",
                                Applicability::MachineApplicable,
                            )),
                        );
                    }
                }
                _ => break,
            }
            if variable && !matches!(token.kind, TokenKind::At | TokenKind::KwFinal) {
                self.error_at_with_help(
                    Span::new(self.file_id, token.range),
                    format!("modifier {} not allowed here", self.token_text(token)),
                    "only annotations and `final` are allowed on a variable",
                );
            }
        }

        let span = if has_any {
            start.merge(self.prev_span())
        } else {
            Span::offsets(self.file_id, start.range.start, start.range.start)
        };
        Modifiers {
            flags,
            annotations,
            span,
        }
    }

    fn add_modifier(&mut self, flags: &mut ModifierFlags, bit: ModifierFlags, name: &str) {
        let span = self.current_span();
        let _ = self.bump();
        if flags.insert(bit) {
            let remove_span = self.span_with_trailing_space(span);
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::SYNTAX,
                    span,
                    format!("repeated modifier '{name}'"),
                )
                .with_help(format!("remove the duplicate `{name}` modifier"))
                .with_suggestion(Suggestion::new(
                    remove_span,
                    "",
                    format!("remove duplicate `{name}` modifier"),
                    Applicability::MachineApplicable,
                )),
            );
        }
    }

    fn span_with_trailing_space(&self, span: Span) -> Span {
        let bytes = self.source.as_bytes();
        let mut end = span.range.end as usize;
        if bytes.get(end) == Some(&b' ') {
            end += 1;
        }
        Span::new(
            span.file,
            TextRange::new(
                span.range.start,
                u32::try_from(end).unwrap_or(span.range.end),
            ),
        )
    }

    /// Return `true` if `non-sealed` occurs at `offset` with no intervening whitespace or comments
    /// (JLS §3.9: `non-sealed` is a single hyphenated keyword token).
    fn is_non_sealed_at(&self, offset: usize) -> bool {
        if !self.peek_is_contextual(offset, "non")
            || self.peek_kind(offset + 1) != TokenKind::Minus
            || !self.peek_is_contextual(offset + 2, "sealed")
        {
            return false;
        }
        let tok0 = self.peek_token(offset);
        let tok1 = self.peek_token(offset + 1);
        let tok2 = self.peek_token(offset + 2);
        tok0.range.end == tok1.range.start && tok1.range.end == tok2.range.start
    }

    /// Look ahead after `sealed` to distinguish the `sealed` modifier from a type or identifier named `sealed`.
    fn is_sealed_modifier_pos(&self) -> bool {
        let mut k = 1usize;
        loop {
            match self.peek_kind(k) {
                TokenKind::KwClass | TokenKind::KwInterface => return true,
                TokenKind::KwPublic
                | TokenKind::KwProtected
                | TokenKind::KwPrivate
                | TokenKind::KwStatic
                | TokenKind::KwAbstract
                | TokenKind::KwStrictfp
                | TokenKind::KwFinal => k += 1,
                TokenKind::Ident if self.is_non_sealed_at(k) => {
                    k += 3;
                }
                TokenKind::Ident if self.peek_is_contextual(k, "sealed") => k += 1,
                TokenKind::At => {
                    // Skip `@Ann(...)`
                    k += 1;
                    while self.peek_kind(k) == TokenKind::Ident
                        || self.peek_kind(k) == TokenKind::Dot
                    {
                        k += 1;
                    }
                    if self.peek_kind(k) == TokenKind::LParen {
                        let mut depth = 1usize;
                        k += 1;
                        while depth > 0 && self.peek_kind(k) != TokenKind::Eof {
                            match self.peek_kind(k) {
                                TokenKind::LParen => depth += 1,
                                TokenKind::RParen => depth -= 1,
                                _ => {}
                            }
                            k += 1;
                        }
                    }
                }
                _ => return false,
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "top-level parser handles ordinary, modular, package-info, and JEP 512 compact units"
    )]
    fn parse_compilation_unit(&mut self) -> CompilationUnit {
        let start = self.current_span();
        let mut package: Option<PackageDecl> = None;
        let mut leading_annotations: Vec<Annotation> = Vec::new();

        // Package declaration (optionally annotated in `package-info.java`)
        // Check if leading annotations are followed by `package` or `open module` / `module`.
        if self.at(TokenKind::At) && self.peek_kind(1) != TokenKind::KwInterface {
            let cp = self.checkpoint();
            let anns = self.parse_annotations();
            if self.at(TokenKind::KwPackage) {
                let pkg_start = anns.first().map_or_else(|| self.current_span(), |a| a.span);
                let _ = self.bump(); // `package`
                let name = self.parse_qualified_name();
                let _ = self.expect(TokenKind::Semi);
                package = Some(PackageDecl {
                    annotations: anns,
                    name,
                    span: pkg_start.merge(self.prev_span()),
                });
            } else {
                self.restore(cp);
            }
        } else if self.at(TokenKind::KwPackage) {
            let pkg_start = self.current_span();
            let _ = self.bump();
            let name = self.parse_qualified_name();
            let _ = self.expect(TokenKind::Semi);
            package = Some(PackageDecl {
                annotations: Vec::new(),
                name,
                span: pkg_start.merge(self.prev_span()),
            });
        }

        // Import declarations
        let mut imports = Vec::new();
        let mut separator = None;
        while self.at(TokenKind::KwImport) || self.at(TokenKind::Semi) {
            if self.eat(TokenKind::Semi) {
                separator.get_or_insert_with(|| self.prev_span());
                continue;
            }
            // A semicolon after the last import can be an empty type declaration.
            if let Some(span) = separator.take() {
                let message = "extraneous semicolon";
                if self.version.feature() >= 21 {
                    self.error_at_with_help(
                        span,
                        message,
                        "remove the semicolon before the import",
                    );
                } else {
                    self.diagnostics
                        .push(Diagnostic::warning(None, span, message));
                }
            }
            imports.push(self.parse_import_decl());
        }

        // Check for modular compilation unit (`[anns] [open] module ...`)
        if self.is_module_decl_start() {
            if let Some(span) = separator.take() {
                self.error_at_with_help(
                    span,
                    "extraneous semicolon",
                    "remove the semicolon before the module declaration",
                );
            }
            if let Some(pkg) = &package {
                self.error_at_with_help(
                    pkg.span,
                    "package declarations not allowed in file module-info.java",
                    "remove the package declaration from this module descriptor",
                );
            }
            let module = self.parse_module_decl();
            if !self.at_eof() {
                self.error_here_with_help(
                    "end of input expected",
                    "remove the extra declarations after the module descriptor",
                );
            }
            let span = start.merge(self.prev_span());
            let arena = std::mem::take(&mut self.arena);
            let expr_count = arena.expr_count();
            return CompilationUnit {
                file_id: self.file_id,
                package,
                imports,
                kind: CompilationUnitKind::Modular(module),
                arena,
                expr_count,
                span,
            };
        }

        // Parse top-level type declarations — or seamlessly promote to JEP 512 CompactSourceFile
        // if a top-level field/method appears without an enclosing class!
        let mut types: Vec<TypeDecl> = Vec::new();
        let mut compact_members: Option<Vec<MemberDecl>> = None;

        while !self.at_eof() {
            if self.eat(TokenKind::Semi) {
                continue;
            }
            let pos_before = self.pos;

            if let Some(members) = compact_members.as_mut() {
                self.parse_compact_member(members);
            } else if !self.diagnostics.has_lex_or_syntax_errors()
                && self.is_top_level_member_not_type()
            {
                // JEP 512 compact source file!
                let member_span = self.current_span();
                if package.is_some() {
                    self.error_at_with_help(
                        member_span,
                        "compact source files cannot declare a package statement",
                        "remove the `package` declaration, or wrap the members in an explicit class declaration",
                    );
                }
                if !self.version.supports_compact_source_files() {
                    self.version_error(member_span, "compact source files", "25");
                }
                let mut members: Vec<MemberDecl> = types.drain(..).map(MemberDecl::Type).collect();
                self.parse_compact_member(&mut members);
                compact_members = Some(members);
            } else {
                let mut mods = self.parse_modifiers();
                if !leading_annotations.is_empty() {
                    let mut combined = std::mem::take(&mut leading_annotations);
                    combined.append(&mut mods.annotations);
                    mods.annotations = combined;
                }
                let decl = self.parse_type_decl_with_modifiers(mods);
                types.push(decl);
            }

            if self.pos == pos_before {
                let err_span = self.current_span();
                self.error_here_with_help(
                    "class, interface, enum, or record expected",
                    "declare a top-level `class`, `interface`, `enum`, or `record`",
                );
                self.sync_to_next_top_level();
                if let Some(members) = compact_members.as_mut() {
                    members.push(MemberDecl::Error(err_span));
                } else {
                    types.push(TypeDecl::Error(err_span));
                }
            }
        }

        let kind = match compact_members {
            Some(members) => CompilationUnitKind::CompactSourceFile(members),
            None => CompilationUnitKind::Ordinary(types),
        };
        let span = start.merge(self.prev_span());
        let arena = std::mem::take(&mut self.arena);
        let expr_count = arena.expr_count();
        CompilationUnit {
            file_id: self.file_id,
            package,
            imports,
            kind,
            arena,
            expr_count,
            span,
        }
    }

    fn parse_compact_member(&mut self, members: &mut Vec<MemberDecl>) {
        let member = self.parse_member_decl(None, super::decls::BodyKind::Class, members);
        if let MemberDecl::Initializer { span, .. } = &member {
            self.error_at_with_help(
                *span,
                "initializer blocks are not allowed in compact source files",
                "move the statements into a method or declare an explicit class",
            );
        }
        members.push(member);
    }

    fn parse_import_decl(&mut self) -> ImportDecl {
        let start = self.current_span();
        let _ = self.expect(TokenKind::KwImport);

        // JEP 511: `import module java.base;`
        if self.is_contextual("module") && self.peek_kind(1) == TokenKind::Ident {
            let mod_span = self.current_span();
            let _ = self.bump();
            if !self.version.supports_module_imports() {
                self.version_error(mod_span, "module import declarations", "25");
            }
            let name = self.parse_qualified_name();
            let _ = self.expect(TokenKind::Semi);
            return ImportDecl {
                kind: ImportKind::Module,
                name,
                span: start.merge(self.prev_span()),
            };
        }

        let is_static = self.eat(TokenKind::KwStatic);
        if is_static && !self.version.supports_generics() {
            self.version_error(start, "static imports", "5");
        }
        let name = self.parse_qualified_name();
        let is_wildcard = if self.at(TokenKind::Dot) && self.peek_kind(1) == TokenKind::Star {
            let _ = self.bump();
            let _ = self.bump();
            true
        } else {
            false
        };
        let _ = self.expect(TokenKind::Semi);
        let kind = match (is_static, is_wildcard) {
            (false, false) => ImportKind::SingleType,
            (false, true) => ImportKind::TypeOnDemand,
            (true, false) => ImportKind::SingleStatic,
            (true, true) => ImportKind::StaticOnDemand,
        };
        ImportDecl {
            kind,
            name,
            span: start.merge(self.prev_span()),
        }
    }

    fn is_module_decl_start(&self) -> bool {
        let mut k = 0usize;
        // Skip leading annotations
        while self.peek_kind(k) == TokenKind::At && self.peek_kind(k + 1) != TokenKind::KwInterface
        {
            k += 1;
            if self.peek_kind(k) == TokenKind::Ident {
                k += 1;
                while self.peek_kind(k) == TokenKind::Dot
                    && self.peek_kind(k + 1) == TokenKind::Ident
                {
                    k += 2;
                }
            }
            if self.peek_kind(k) == TokenKind::LParen {
                let mut depth = 1usize;
                k += 1;
                while depth > 0 && self.peek_kind(k) != TokenKind::Eof {
                    match self.peek_kind(k) {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
            }
        }
        if self.peek_is_contextual(k, "open") && self.peek_is_contextual(k + 1, "module") {
            k += 1;
        }
        if !self.peek_is_contextual(k, "module") || self.peek_kind(k + 1) != TokenKind::Ident {
            return false;
        }
        k += 2;
        while self.peek_kind(k) == TokenKind::Dot && self.peek_kind(k + 1) == TokenKind::Ident {
            k += 2;
        }
        matches!(self.peek_kind(k), TokenKind::LBrace | TokenKind::Eof)
    }

    /// Distinguish a top-level field/method (JEP 512 compact source file) from a type declaration.
    fn is_top_level_member_not_type(&mut self) -> bool {
        let cp = self.checkpoint();
        let _ = self.parse_modifiers();
        let is_type = self.is_type_keyword_here();
        self.restore(cp);
        if is_type {
            return false;
        }
        // If we see `void`, primitive type, `<typeParams>`, or an identifier followed by ident/`[`/`<`/`.`/`(` -> member!
        let cp2 = self.checkpoint();
        let _ = self.parse_modifiers();
        let looks_like_member = matches!(
            self.current(),
            TokenKind::KwVoid | TokenKind::Lt | TokenKind::LBrace
        ) || self.current().is_primitive_type()
            || (self.at(TokenKind::Ident)
                && matches!(
                    self.peek_kind(1),
                    TokenKind::Ident
                        | TokenKind::Lt
                        | TokenKind::LBracket
                        | TokenKind::Dot
                        | TokenKind::At
                ));
        self.restore(cp2);
        looks_like_member
    }

    pub(crate) fn is_type_keyword_here(&self) -> bool {
        match self.current() {
            TokenKind::KwClass | TokenKind::KwInterface | TokenKind::KwEnum => true,
            TokenKind::At if self.peek_kind(1) == TokenKind::KwInterface => true,
            TokenKind::Ident if self.is_record_decl_here() => true,
            _ => false,
        }
    }

    fn is_record_decl_here(&self) -> bool {
        if !self.is_contextual("record") || self.peek_kind(1) != TokenKind::Ident {
            return false;
        }
        match self.peek_kind(2) {
            TokenKind::Lt => true,
            TokenKind::LParen => {
                if self.version.supports_records() {
                    return true;
                }
                // Under `-source <= 15`, `record` is an ordinary identifier and may be a method
                // return type (e.g. `record foo(int x);` or `record foo(int x) { return null; }`).
                // Only treat `record Ident(...)` as a record declaration (to produce a helpful
                // version diagnostic) when what follows `)` clearly starts a record body.
                let mut depth = 1usize;
                let mut k = 3usize;
                while depth > 0 {
                    match self.peek_kind(k) {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => depth -= 1,
                        TokenKind::Eof => return false,
                        _ => {}
                    }
                    k += 1;
                }
                match self.peek_kind(k) {
                    TokenKind::KwImplements => true,
                    TokenKind::LBrace => {
                        let mut brace_depth = 1usize;
                        let mut j = k + 1;
                        while brace_depth > 0 {
                            match self.peek_kind(j) {
                                TokenKind::LBrace => brace_depth += 1,
                                TokenKind::RBrace => brace_depth -= 1,
                                TokenKind::Eof => break,
                                TokenKind::KwReturn
                                | TokenKind::KwThrow
                                | TokenKind::KwIf
                                | TokenKind::KwWhile
                                | TokenKind::KwFor
                                | TokenKind::KwDo
                                | TokenKind::KwSwitch
                                | TokenKind::KwTry
                                    if brace_depth == 1 =>
                                {
                                    return false;
                                }
                                TokenKind::KwSynchronized
                                    if brace_depth == 1
                                        && self.peek_kind(j + 1) == TokenKind::LParen =>
                                {
                                    return false;
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

fn expected_token_help(kind: TokenKind) -> String {
    match kind {
        TokenKind::Semi => "add a `;` to terminate the statement or declaration".to_string(),
        TokenKind::RParen | TokenKind::RBrace | TokenKind::RBracket => {
            format!("add the missing closing {}", kind.description())
        }
        TokenKind::LParen | TokenKind::LBrace | TokenKind::LBracket => {
            format!("insert {} here", kind.description())
        }
        TokenKind::Colon => {
            "add `:` after the `case`/`default` label or ternary `?` branch".to_string()
        }
        TokenKind::KwWhile => {
            "a `do { ... }` loop must end with `while (<condition>);`".to_string()
        }
        _ => format!("insert {} here", kind.description()),
    }
}
