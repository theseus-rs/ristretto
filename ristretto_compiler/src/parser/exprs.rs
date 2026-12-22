//! Pratt expression parser covering all Java 1.0–25 expressions, lambdas, method refs,
//! casts, patterns, switch expressions, and array initializers.

use crate::ast::{
    ArrayInit, AssignOp, AstArena, BinaryOp, ExprId, ExprKind, ExprList, Ident, InstanceOfCheck,
    InstanceOfExpr, LambdaBody, LambdaExpr, LambdaParams, Literal, MethodCallExpr, MethodRefExpr,
    MethodRefReceiver, Modifiers, NewArrayExpr, NewClassExpr, Param, QualifiedName, TypeRef,
    TypeSegment, UnaryOp,
};
use crate::lexer::{
    TokenKind, decode_char_literal_with_surrogates, decode_string_literal_units_with_surrogates,
    decode_text_block_units_with_surrogates,
};
use crate::parser::Parser;
use crate::parser::decls::BodyKind;
use smallvec::SmallVec;

impl Parser<'_> {
    pub(crate) fn parse_var_initializer(&mut self) -> ExprId {
        if self.at(TokenKind::LBrace) {
            let init = self.parse_array_init();
            let span = init.span;
            self.alloc_expr(ExprKind::ArrayInit(init), span)
        } else {
            self.parse_expr()
        }
    }

    pub(crate) fn parse_array_init(&mut self) -> ArrayInit {
        self.nested(Self::parse_array_init_inner)
            .unwrap_or_else(|| ArrayInit {
                elements: ExprList::EMPTY,
                span: self.current_span(),
            })
    }

    fn parse_array_init_inner(&mut self) -> ArrayInit {
        let start = self.current_span();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return ArrayInit {
                elements: ExprList::EMPTY,
                span: start,
            };
        }
        let mut elements: SmallVec<[ExprId; 8]> = SmallVec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            elements.push(self.parse_var_initializer());
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let _ = self.expect_closing(TokenKind::RBrace, open_span);
        let elements = self.arena.alloc_expr_list(&elements);
        ArrayInit {
            elements,
            span: start.merge(self.prev_span()),
        }
    }

    pub(crate) fn parse_expr(&mut self) -> ExprId {
        self.parse_expr_with_lambda(true)
    }

    // A switch `when` guard accepts any `Expression` (including assignments),
    // while keeping a trailing identifier from merging with the rule arrow `->`.
    pub(crate) fn parse_switch_guard(&mut self) -> ExprId {
        self.parse_expr_with_lambda(false)
    }

    fn parse_expr_with_lambda(&mut self, allow_lambda: bool) -> ExprId {
        #[cfg(not(target_family = "wasm"))]
        {
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
                self.parse_expr_body(allow_lambda)
            })
        }
        #[cfg(target_family = "wasm")]
        {
            self.parse_expr_body(allow_lambda)
        }
    }

    fn parse_expr_body(&mut self, allow_lambda: bool) -> ExprId {
        // Lambda check: `x -> ...`, `_ -> ...`, `(params) -> ...`
        if allow_lambda && self.is_lambda_start() {
            return self.parse_lambda();
        }
        let lhs = self.parse_conditional(allow_lambda);
        if let Some(op) = self.eat_assign_op() {
            let rhs = self.parse_expr_with_lambda(allow_lambda);
            let span = self.arena.expr_span(lhs).merge(self.arena.expr_span(rhs));
            self.alloc_expr(
                ExprKind::Assign {
                    op,
                    target: lhs,
                    value: rhs,
                },
                span,
            )
        } else {
            lhs
        }
    }

    pub(crate) fn parse_conditional_expr(&mut self) -> ExprId {
        self.parse_conditional(true)
    }

    // A trailing identifier in a switch label/guard may immediately
    // precede the rule arrow. Only nested expressions can start lambdas.
    pub(crate) fn parse_switch_condition(&mut self) -> ExprId {
        self.parse_conditional(false)
    }

    fn parse_conditional(&mut self, allow_lambda: bool) -> ExprId {
        // The third operand is right-associative. Build that spine backwards
        // without a parser stack frame for every alternative.
        let mut pending = SmallVec::<[_; 2]>::new();
        let mut expr = self.parse_binary_expr(1, allow_lambda);
        while self.eat(TokenKind::Question) {
            let then_expr = self.parse_expr();
            let _ = self.expect(TokenKind::Colon);
            pending.push((expr, then_expr));
            if allow_lambda && self.is_lambda_start() {
                expr = self.parse_lambda();
                break;
            }
            expr = self.parse_binary_expr(1, allow_lambda);
        }
        for (cond, then_expr) in pending.into_iter().rev() {
            let span = self.arena.expr_span(cond).merge(self.arena.expr_span(expr));
            expr = self.alloc_expr(
                ExprKind::Conditional {
                    cond,
                    then_expr,
                    else_expr: expr,
                },
                span,
            );
        }
        expr
    }

    fn parse_binary_expr(&mut self, min_prec: u8, allow_lambda: bool) -> ExprId {
        let mut lhs = self.parse_unary_expr(allow_lambda);
        loop {
            if self.at(TokenKind::KwInstanceof) && min_prec <= 7 {
                let _ = self.bump();
                let check = self.parse_instanceof_rhs();
                let span = self.arena.expr_span(lhs).merge(self.prev_span());
                lhs = self.alloc_expr(
                    ExprKind::InstanceOf(Box::new(InstanceOfExpr { expr: lhs, check })),
                    span,
                );
                continue;
            }
            let Some((op, prec)) = binary_op_prec(self.current()) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            let _ = self.bump();
            let rhs = self.parse_binary_expr(prec + 1, allow_lambda);
            let span = self.arena.expr_span(lhs).merge(self.arena.expr_span(rhs));
            lhs = self.alloc_expr(
                ExprKind::Binary {
                    op,
                    left: lhs,
                    right: rhs,
                },
                span,
            );
        }
        lhs
    }

    fn parse_instanceof_rhs(&mut self) -> InstanceOfCheck {
        let cp = self.checkpoint();
        // Leading annotations can belong to a plain type test. Only an
        // explicit modifier or a following binding/deconstruction requires a pattern.
        let has_modifier = if self.at(TokenKind::At) {
            let mods = self.parse_modifiers();
            self.restore(cp);
            !mods.flags.is_empty()
        } else {
            self.at(TokenKind::KwFinal)
        };
        let ty = if has_modifier {
            None
        } else {
            Some(self.parse_reference_type())
        };
        if let Some(ty) = ty
            && !matches!(
                self.current(),
                TokenKind::Ident | TokenKind::KwUnderscore | TokenKind::LParen
            )
        {
            return InstanceOfCheck::Type(ty);
        }
        self.restore(cp);
        let pat = self.parse_pattern();
        if !self.version.supports_records() {
            self.version_error(pat.span(), "pattern matching in instanceof", "16");
        }
        InstanceOfCheck::Pattern(pat)
    }

    fn parse_unary_expr(&mut self, allow_lambda: bool) -> ExprId {
        // Prefixes associate right to left. Consume them without one parser
        // frame per operator, then wrap the operand from the inside out.
        let mut prefixes = SmallVec::<[_; 4]>::new();
        loop {
            let op = match self.current() {
                TokenKind::PlusPlus => UnaryOp::PreInc,
                TokenKind::MinusMinus => UnaryOp::PreDec,
                TokenKind::Plus => UnaryOp::Plus,
                TokenKind::Minus => UnaryOp::Neg,
                TokenKind::Tilde => UnaryOp::BitNot,
                TokenKind::Bang => UnaryOp::LogNot,
                _ => break,
            };
            prefixes.push((op, self.current_span()));
            let _ = self.bump();
        }
        let mut expr = if self.at(TokenKind::LParen) {
            self.try_parse_cast_expr(allow_lambda)
                .unwrap_or_else(|| self.parse_postfix_expr())
        } else {
            self.parse_postfix_expr()
        };
        for (op, start) in prefixes.into_iter().rev() {
            let span = start.merge(self.arena.expr_span(expr));
            expr = self.alloc_expr(ExprKind::Unary { op, expr }, span);
        }
        expr
    }

    fn try_parse_cast_expr(&mut self, allow_lambda: bool) -> Option<ExprId> {
        // Fast zero-alloc lookahead: reject obvious non-cast parenthesized expressions such as
        // `(a + b)`, `(f(x))`, `(a[i])`, `((x))`, `(42)`, `(!b)` before checkpointing or
        // allocating any `TypeRef`.
        let k1 = self.peek_kind(1);
        if !k1.is_primitive_type() && !matches!(k1, TokenKind::Ident | TokenKind::At) {
            return None;
        }
        if k1 == TokenKind::Ident {
            match self.peek_kind(2) {
                TokenKind::RParen => {
                    let k3 = self.peek_kind(3);
                    if !can_start_ref_cast_operand(k3) && k3 != TokenKind::KwUnderscore {
                        return None;
                    }
                }
                TokenKind::LBracket => {
                    if !matches!(self.peek_kind(3), TokenKind::RBracket | TokenKind::At) {
                        return None;
                    }
                }
                TokenKind::Dot | TokenKind::Lt | TokenKind::Amp | TokenKind::At => {}
                _ => return None,
            }
        } else if k1.is_primitive_type() {
            match self.peek_kind(2) {
                TokenKind::RParen => {
                    if !can_start_unary_expr(self.peek_kind(3)) {
                        return None;
                    }
                }
                TokenKind::LBracket | TokenKind::At => {}
                _ => return None,
            }
        }

        let start = self.current_span();
        let cp = self.checkpoint();
        let _ = self.bump(); // `(`

        // Primitive cast: `(int) x` or `(int[]) x`
        let first_ty = self.parse_reference_type();
        if matches!(first_ty, TypeRef::Error(_)) {
            self.restore(cp);
            return None;
        }
        let ty = if self.at(TokenKind::Amp) {
            // Intersection cast: `(A & B) x` (Java 8+)
            let mut bounds = vec![first_ty];
            while self.eat(TokenKind::Amp) {
                bounds.push(self.parse_reference_type());
            }
            let span = bounds
                .first()
                .map_or(start, TypeRef::span)
                .merge(self.prev_span());
            TypeRef::Intersection(bounds, span)
        } else {
            first_ty
        };

        if !self.eat(TokenKind::RParen) {
            self.restore(cp);
            return None;
        }

        // Disambiguate `(x) - y` vs `(int) -y` and `(Foo) bar` vs `(Foo) + bar` (JLS §15.16):
        let is_prim_non_array = matches!(ty, TypeRef::Primitive { .. });
        let next = self.current();
        // A switch rule's arrow terminates the label or guard, including a cast operand.
        let lambda = allow_lambda && !is_prim_non_array && self.is_lambda_start();
        let valid_cast_operand = if is_prim_non_array {
            // Primitive cast can be followed by ANY unary expression including `+`, `-`, `++`, `--`!
            can_start_unary_expr(next)
        } else {
            // Reference cast: cannot be followed by `+`, `-`, `++`, `--`!
            can_start_ref_cast_operand(next) || lambda
        };

        if !valid_cast_operand {
            self.restore(cp);
            return None;
        }

        if matches!(ty, TypeRef::Intersection(..)) && !self.version.supports_lambdas() {
            self.version_error(start, "intersection casts", "8");
        }
        let operand = if lambda {
            self.parse_lambda()
        } else {
            crate::grow_stack(|| self.parse_unary_expr(allow_lambda))
        };
        let span = start.merge(self.arena.expr_span(operand));
        Some(self.alloc_expr(
            ExprKind::Cast {
                ty: Box::new(ty),
                expr: operand,
            },
            span,
        ))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "postfix expression loop handles member access, calls, method refs, casts, and array indexing"
    )]
    fn parse_postfix_expr(&mut self) -> ExprId {
        let mut expr = self.parse_primary_expr();
        loop {
            match self.current() {
                TokenKind::Dot => {
                    let _ = self.bump();
                    if self.eat(TokenKind::KwClass) {
                        let span = self.arena.expr_span(expr).merge(self.prev_span());
                        if let Some(ty) = expr_to_type_ref(&self.arena, expr) {
                            expr = self.alloc_expr(ExprKind::ClassLiteral(Box::new(ty)), span);
                        } else {
                            self.error_at_with_help(
                                span,
                                "illegal start of class literal",
                                "use a type name before `.class`",
                            );
                            expr = self.alloc_expr(ExprKind::Error, span);
                        }
                        continue;
                    }
                    if self.eat(TokenKind::KwThis) {
                        let span = self.arena.expr_span(expr).merge(self.prev_span());
                        if let Some(qual) = expr_to_qualified_name(&self.arena, expr) {
                            expr = self.alloc_expr(ExprKind::This(Some(Box::new(qual))), span);
                        } else {
                            self.error_at_with_help(
                                span,
                                "illegal qualifier for 'this'",
                                "qualify `this` with an enclosing type name",
                            );
                            expr = self.alloc_expr(ExprKind::Error, span);
                        }
                        continue;
                    }
                    if self.at(TokenKind::KwSuper) && self.peek_kind(1) == TokenKind::LParen {
                        // Qualified superclass constructor invocation (`qual.super(...)`); handled in `parse_expr_stmt`.
                        self.pos = self.pos.saturating_sub(1); // un-consume `.`
                        break;
                    }
                    if self.at(TokenKind::Lt) {
                        let cp = self.checkpoint();
                        let _ta = self.parse_type_arguments();
                        let is_qual_super_ctor =
                            self.at(TokenKind::KwSuper) && self.peek_kind(1) == TokenKind::LParen;
                        self.restore(cp);
                        if is_qual_super_ctor {
                            self.pos = self.pos.saturating_sub(1); // un-consume `.`
                            break;
                        }
                    }
                    if self.eat(TokenKind::KwSuper) {
                        let span = self.arena.expr_span(expr).merge(self.prev_span());
                        if let Some(qual) = expr_to_qualified_name(&self.arena, expr) {
                            expr = self.alloc_expr(ExprKind::Super(Some(Box::new(qual))), span);
                        } else {
                            self.error_at_with_help(
                                span,
                                "illegal qualifier for 'super'",
                                "qualify `super` with an enclosing type name",
                            );
                            expr = self.alloc_expr(ExprKind::Error, span);
                        }
                        continue;
                    }
                    if self.at(TokenKind::KwNew) {
                        expr = self.parse_new_expr(Some(expr));
                        continue;
                    }
                    let type_args = if self.at(TokenKind::Lt) {
                        self.parse_type_arguments()
                    } else {
                        Vec::new()
                    };
                    let name = self.parse_ident();
                    if self.at(TokenKind::LParen) {
                        let args = self.parse_call_arguments();
                        let span = self.arena.expr_span(expr).merge(self.prev_span());
                        let call_id = self.arena.alloc_method_call(MethodCallExpr {
                            receiver: Some(expr),
                            type_args,
                            name,
                            args,
                        });
                        expr = self.alloc_expr(ExprKind::MethodCall(call_id), span);
                    } else {
                        let span = self.arena.expr_span(expr).merge(name.span);
                        expr = self.alloc_expr(
                            ExprKind::FieldAccess {
                                receiver: expr,
                                name,
                            },
                            span,
                        );
                    }
                }
                TokenKind::LBracket => {
                    let _ = self.bump();
                    let index = self.parse_expr();
                    let _ = self.expect(TokenKind::RBracket);
                    let span = self.arena.expr_span(expr).merge(self.prev_span());
                    expr = self.alloc_expr(ExprKind::ArrayAccess { array: expr, index }, span);
                }
                TokenKind::ColonColon => {
                    let _ = self.bump();
                    if !self.version.supports_lambdas() {
                        self.version_error(self.prev_span(), "method references", "8");
                    }
                    let type_args = if self.at(TokenKind::Lt) {
                        self.parse_type_arguments()
                    } else {
                        Vec::new()
                    };
                    let name = if self.eat(TokenKind::KwNew) {
                        Ident::new("new", self.prev_span())
                    } else {
                        self.parse_ident()
                    };
                    let expr_span = self.arena.expr_span(expr);
                    let receiver = match &self.arena.expr(expr).kind {
                        ExprKind::Super(q) => {
                            MethodRefReceiver::Super(q.as_deref().cloned(), expr_span)
                        }
                        _ => MethodRefReceiver::Expr(expr),
                    };
                    let span = expr_span.merge(name.span);
                    expr = self.alloc_expr(
                        ExprKind::MethodRef(Box::new(MethodRefExpr {
                            receiver,
                            type_args,
                            name,
                        })),
                        span,
                    );
                }
                TokenKind::PlusPlus => {
                    let _ = self.bump();
                    let span = self.arena.expr_span(expr).merge(self.prev_span());
                    expr = self.alloc_expr(
                        ExprKind::Unary {
                            op: UnaryOp::PostInc,
                            expr,
                        },
                        span,
                    );
                }
                TokenKind::MinusMinus => {
                    let _ = self.bump();
                    let span = self.arena.expr_span(expr).merge(self.prev_span());
                    expr = self.alloc_expr(
                        ExprKind::Unary {
                            op: UnaryOp::PostDec,
                            expr,
                        },
                        span,
                    );
                }
                _ => break,
            }
        }
        expr
    }

    #[expect(
        clippy::too_many_lines,
        reason = "primary expression parser covers all Java 1.0–25 literals, lambdas, switch exprs, and class literals"
    )]
    fn parse_primary_expr(&mut self) -> ExprId {
        let start = self.current_span();

        // Check for type-based class literals (`int.class`, `int[].class`, `void.class`, `String[].class`)
        // or type-based method references (`List<String>::size`, `int[]::new`, `Foo<Bar>::new`).
        if let Some(expr) = self.try_parse_type_class_literal_or_method_ref() {
            return expr;
        }

        match self.current() {
            TokenKind::IntLiteral => {
                let tok = self.bump();
                let lit = crate::sema::const_eval::parse_int_ast_literal(self.token_text(tok));
                self.alloc_expr(ExprKind::Literal(lit), start)
            }
            TokenKind::FloatLiteral => {
                let tok = self.bump();
                let lit = crate::sema::const_eval::parse_float_ast_literal(self.token_text(tok));
                self.alloc_expr(ExprKind::Literal(lit), start)
            }
            TokenKind::CharLiteral => {
                let tok_idx = self.pos;
                let _ = self.bump();
                let raw = self.stream.text_at(tok_idx, self.source);
                let (base_off, surrogates) = match self.stream.decoded_range_at(tok_idx) {
                    Some(range) => (range.start, self.stream.surrogates_in(range)),
                    None => (0, &[][..]),
                };
                let ch = if raw.len() >= 2 && raw.ends_with('\'') {
                    match decode_char_literal_with_surrogates(
                        raw,
                        base_off,
                        surrogates,
                        self.version,
                    ) {
                        Ok(c) => c,
                        Err(msg) => {
                            let help = literal_decode_help(&msg);
                            self.error_at_with_help(start, msg, help);
                            0
                        }
                    }
                } else {
                    0
                };
                self.alloc_expr(ExprKind::Literal(Literal::Char(ch)), start)
            }
            TokenKind::StringLiteral => {
                let tok_idx = self.pos;
                let _ = self.bump();
                let raw = self.stream.text_at(tok_idx, self.source);
                let (base_off, surrogates) = match self.stream.decoded_range_at(tok_idx) {
                    Some(range) => (range.start, self.stream.surrogates_in(range)),
                    None => (0, &[][..]),
                };
                let s = match decode_string_literal_units_with_surrogates(
                    raw,
                    base_off,
                    surrogates,
                    self.version,
                ) {
                    Ok(val) => val,
                    Err(msg) => {
                        let help = literal_decode_help(&msg);
                        self.error_at_with_help(start, msg, help);
                        Vec::new()
                    }
                };
                let str_id = self.arena.alloc_string(s);
                self.alloc_expr(ExprKind::Literal(Literal::String(str_id)), start)
            }
            TokenKind::TextBlock => {
                let tok_idx = self.pos;
                let _ = self.bump();
                let raw = self.stream.text_at(tok_idx, self.source);
                let (base_off, surrogates) = match self.stream.decoded_range_at(tok_idx) {
                    Some(range) => (range.start, self.stream.surrogates_in(range)),
                    None => (0, &[][..]),
                };
                let s = match decode_text_block_units_with_surrogates(
                    raw,
                    base_off,
                    surrogates,
                    self.version,
                ) {
                    Ok(val) => val,
                    Err(msg) => {
                        let help = literal_decode_help(&msg);
                        self.error_at_with_help(start, msg, help);
                        Vec::new()
                    }
                };
                let str_id = self.arena.alloc_string(s);
                self.alloc_expr(ExprKind::Literal(Literal::String(str_id)), start)
            }
            TokenKind::KwTrue => {
                let _ = self.bump();
                self.alloc_expr(ExprKind::Literal(Literal::Bool(true)), start)
            }
            TokenKind::KwFalse => {
                let _ = self.bump();
                self.alloc_expr(ExprKind::Literal(Literal::Bool(false)), start)
            }
            TokenKind::KwNull => {
                let _ = self.bump();
                self.alloc_expr(ExprKind::Literal(Literal::Null), start)
            }
            TokenKind::KwThis => {
                let _ = self.bump();
                self.alloc_expr(ExprKind::This(None), start)
            }
            TokenKind::KwSuper => {
                let _ = self.bump();
                self.alloc_expr(ExprKind::Super(None), start)
            }
            TokenKind::KwNew => self.parse_new_expr(None),
            TokenKind::KwSwitch => {
                let block = self.parse_switch_block();
                if !self.version.supports_switch_expressions() {
                    self.version_error(block.span, "switch expressions", "14");
                }
                let span = block.span;
                self.alloc_expr(ExprKind::Switch(Box::new(block)), span)
            }
            TokenKind::LParen => {
                let _ = self.bump();
                let inner = self.parse_expr();
                let _ = self.expect(TokenKind::RParen);
                let span = start.merge(self.prev_span());
                self.alloc_expr(ExprKind::Paren(inner), span)
            }
            TokenKind::Ident => {
                let ident = self.parse_ident();
                if self.at(TokenKind::LParen) {
                    if ident.name == "yield" && self.version.supports_switch_expressions() {
                        self.error_at_with_help(
                            ident.span,
                            "invalid use of a restricted identifier 'yield'",
                            "qualify the method with a receiver or type name",
                        );
                    }
                    let args = self.parse_call_arguments();
                    let span = start.merge(self.prev_span());
                    let call_id = self.arena.alloc_method_call(MethodCallExpr {
                        receiver: None,
                        type_args: Vec::new(),
                        name: ident,
                        args,
                    });
                    self.alloc_expr(ExprKind::MethodCall(call_id), span)
                } else {
                    self.alloc_expr(ExprKind::Ident(ident), start)
                }
            }
            _ => {
                self.error_here_with_help("expression expected", "provide a valid expression here");
                self.alloc_expr(ExprKind::Error, start)
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Zero-alloc lookahead guard plus class literal and method reference parsing"
    )]
    fn try_parse_type_class_literal_or_method_ref(&mut self) -> Option<ExprId> {
        let start = self.current_span();

        // `void.class`
        if self.at(TokenKind::KwVoid)
            && self.peek_kind(1) == TokenKind::Dot
            && self.peek_kind(2) == TokenKind::KwClass
        {
            let _ = self.bump();
            let _ = self.bump();
            let _ = self.bump();
            let span = start.merge(self.prev_span());
            return Some(
                self.alloc_expr(ExprKind::ClassLiteral(Box::new(TypeRef::Void(start))), span),
            );
        }

        // Primitive type literal (`int.class`, `int[][].class`) or primitive array constructor ref (`int[]::new`)
        if self.current().is_primitive_type() {
            let cp = self.checkpoint();
            let ty = self.parse_reference_type();
            if !type_ref_has_annotations(&ty)
                && self.eat(TokenKind::Dot)
                && self.eat(TokenKind::KwClass)
            {
                let span = start.merge(self.prev_span());
                return Some(self.alloc_expr(ExprKind::ClassLiteral(Box::new(ty)), span));
            }
            if self.eat(TokenKind::ColonColon) {
                if !self.version.supports_lambdas() {
                    self.version_error(self.prev_span(), "method references", "8");
                }
                let type_args = if self.at(TokenKind::Lt) {
                    self.parse_type_arguments()
                } else {
                    Vec::new()
                };
                let name = if self.eat(TokenKind::KwNew) {
                    Ident::new("new", self.prev_span())
                } else {
                    self.parse_ident()
                };
                let span = start.merge(name.span);
                return Some(self.alloc_expr(
                    ExprKind::MethodRef(Box::new(MethodRefExpr {
                        receiver: MethodRefReceiver::Type(ty),
                        type_args,
                        name,
                    })),
                    span,
                ));
            }
            self.restore(cp);
            return None;
        }

        // Parameterized / array reference type followed by `.class` or `::`:
        // e.g. `String[].class`, `List<String>::size`, `Map<K, V>[]::new`, `Foo<Bar>::new`
        let annotated = self.at(TokenKind::At);
        if annotated || self.at(TokenKind::Ident) {
            // A leading type annotation is itself sufficient to try a type receiver.
            let mut k = usize::from(!annotated);
            while self.peek_kind(k) == TokenKind::Dot && self.peek_kind(k + 1) == TokenKind::Ident {
                k += 2;
            }
            let plausible = match self.peek_kind(k) {
                TokenKind::LBracket => {
                    matches!(self.peek_kind(k + 1), TokenKind::RBracket | TokenKind::At)
                }
                TokenKind::At => true,
                TokenKind::Dot => self.peek_kind(k + 1) == TokenKind::At,
                TokenKind::Lt => {
                    // Quick zero-alloc scan for balanced `<...>` followed by `.`, `[`, `::`, or `@`
                    // (rejects `i < n`, `a < b && c > d`, etc. immediately without checkpointing).
                    let mut depth = 1u32;
                    let mut j = k + 1;
                    let mut matched = false;
                    while j < k + 96 {
                        match self.peek_kind(j) {
                            // An annotation's arguments can contain arbitrary operators,
                            // parentheses and braces. Let the type parser handle them.
                            TokenKind::At => {
                                matched = true;
                                break;
                            }
                            TokenKind::Lt => depth += 1,
                            TokenKind::Gt => {
                                depth -= 1;
                                if depth == 0 {
                                    matched = matches!(
                                        self.peek_kind(j + 1),
                                        TokenKind::Dot
                                            | TokenKind::LBracket
                                            | TokenKind::ColonColon
                                            | TokenKind::At
                                    );
                                    break;
                                }
                            }
                            TokenKind::GtGt => {
                                if depth <= 2 {
                                    depth = 0;
                                    matched = matches!(
                                        self.peek_kind(j + 1),
                                        TokenKind::Dot
                                            | TokenKind::LBracket
                                            | TokenKind::ColonColon
                                            | TokenKind::At
                                    );
                                    break;
                                }
                                depth -= 2;
                            }
                            TokenKind::GtGtGt => {
                                if depth <= 3 {
                                    depth = 0;
                                    matched = matches!(
                                        self.peek_kind(j + 1),
                                        TokenKind::Dot
                                            | TokenKind::LBracket
                                            | TokenKind::ColonColon
                                            | TokenKind::At
                                    );
                                    break;
                                }
                                depth -= 3;
                            }
                            TokenKind::Semi
                            | TokenKind::LBrace
                            | TokenKind::RBrace
                            | TokenKind::LParen
                            | TokenKind::RParen
                            | TokenKind::AmpAmp
                            | TokenKind::PipePipe
                            | TokenKind::Eq
                            | TokenKind::EqEq
                            | TokenKind::BangEq
                            | TokenKind::Plus
                            | TokenKind::Minus
                            | TokenKind::Star
                            | TokenKind::Slash
                            | TokenKind::Eof => break,
                            _ => {}
                        }
                        j += 1;
                    }
                    // If a very long type-argument list exceeded the scan cap without hitting an
                    // expression terminator, fall through safely to full speculative parse.
                    matched || (depth > 0 && j >= k + 96)
                }
                _ => false,
            };
            if !plausible {
                return None;
            }
            let cp = self.checkpoint();
            let ty = self.parse_reference_type();
            let has_type_syntax = match &ty {
                TypeRef::Array { .. } => true,
                TypeRef::Named { segments, .. } => {
                    annotated
                        || segments
                            .iter()
                            .any(|s| s.type_args.is_some() || !s.annotations.is_empty())
                }
                _ => false,
            };
            if has_type_syntax {
                if !annotated
                    && !type_ref_has_annotations(&ty)
                    && self.eat(TokenKind::Dot)
                    && self.eat(TokenKind::KwClass)
                {
                    let span = start.merge(self.prev_span());
                    return Some(self.alloc_expr(ExprKind::ClassLiteral(Box::new(ty)), span));
                }
                if self.eat(TokenKind::ColonColon) {
                    if !self.version.supports_lambdas() {
                        self.version_error(self.prev_span(), "method references", "8");
                    }
                    let type_args = if self.at(TokenKind::Lt) {
                        self.parse_type_arguments()
                    } else {
                        Vec::new()
                    };
                    let name = if self.eat(TokenKind::KwNew) {
                        Ident::new("new", self.prev_span())
                    } else {
                        self.parse_ident()
                    };
                    let span = start.merge(name.span);
                    return Some(self.alloc_expr(
                        ExprKind::MethodRef(Box::new(MethodRefExpr {
                            receiver: MethodRefReceiver::Type(ty),
                            type_args,
                            name,
                        })),
                        span,
                    ));
                }
            }
            self.restore(cp);
        }
        None
    }

    fn parse_new_expr(&mut self, qualifier: Option<ExprId>) -> ExprId {
        let start = qualifier.map_or_else(|| self.current_span(), |q| self.arena.expr_span(q));
        let _ = self.expect(TokenKind::KwNew);

        let constructor_type_args = if self.at(TokenKind::Lt) {
            self.parse_type_arguments()
        } else {
            Vec::new()
        };

        let anns = self.parse_annotations();
        let base_ty = if let Some(prim) = self.eat_primitive_kind() {
            TypeRef::Primitive {
                annotations: anns,
                kind: prim,
                span: start.merge(self.prev_span()),
            }
        } else {
            self.parse_named_type_with_annotations(anns, true)
        };

        // Array creation: `new T[n][]` or `new T[] { ... }`
        if self.at(TokenKind::LBracket)
            || (self.at(TokenKind::At) && self.peek_after_annotations_is(TokenKind::LBracket))
        {
            return self.parse_new_array(start, base_ty);
        }

        // Class instance creation: `new T(args) [{ body }]`
        if let TypeRef::Named { segments, .. } = &base_ty
            && let Some(args) = segments.last().and_then(|seg| seg.type_args.as_deref())
        {
            self.reject_direct_wildcards(args);
        }
        let args = self.parse_call_arguments();
        let anonymous_body = self
            .at(TokenKind::LBrace)
            .then(|| self.parse_class_body(None, BodyKind::Class));
        if anonymous_body.is_some()
            && self.version.feature() < 9
            && matches!(&base_ty, TypeRef::Named { segments, .. }
                if segments.last().is_some_and(|s| s.type_args.as_ref().is_some_and(Vec::is_empty)))
        {
            self.version_error(start, "diamond operator with anonymous classes", "9");
        }
        let span = start.merge(self.prev_span());
        self.alloc_expr(
            ExprKind::NewClass(Box::new(NewClassExpr {
                qualifier,
                constructor_type_args,
                ty: base_ty,
                args,
                anonymous_body,
            })),
            span,
        )
    }

    fn parse_new_array(&mut self, start: crate::Span, base_ty: TypeRef) -> ExprId {
        let mut dims = Vec::new();
        let mut annotations = Vec::new();
        loop {
            let cp = self.checkpoint();
            let dim_anns = self.parse_annotations();
            if self.eat(TokenKind::LBracket) {
                self.check_array_rank(dims.len() + 1);
                if !dim_anns.is_empty() {
                    annotations.push((dims.len(), dim_anns, self.prev_span()));
                }
                if self.eat(TokenKind::RBracket) {
                    dims.push(None);
                } else {
                    if matches!(dims.last(), Some(None)) {
                        self.error_here_with_help(
                            "array dimension after empty dimension",
                            "put sized dimensions first",
                        );
                    }
                    let dim_expr = self.parse_expr();
                    let _ = self.expect(TokenKind::RBracket);
                    dims.push(Some(dim_expr));
                }
            } else {
                self.restore(cp);
                break;
            }
        }
        let sized = matches!(dims.first(), Some(Some(_)));
        if sized && self.at(TokenKind::LBrace) {
            self.error_here_with_help(
                "array creation with both dimension expressions and initialization",
                "remove the dimension expressions or the initializer",
            );
        } else if !sized && !self.at(TokenKind::LBrace) {
            self.error_here_with_help(
                "array dimension missing",
                "supply a dimension or an array initializer",
            );
        }
        let initializer = self.at(TokenKind::LBrace).then(|| self.parse_array_init());
        let span = start.merge(self.prev_span());
        // Keep annotations grouped by dimension for TYPE_USE checking.
        // Unannotated creation keeps the compact base-only representation.
        let mut element_type = base_ty;
        if !annotations.is_empty() {
            let mut layers = vec![(Vec::new(), span); dims.len().min(255)];
            for (index, anns, bracket) in annotations {
                if let Some(slot) = layers.get_mut(index) {
                    *slot = (anns, bracket);
                }
            }
            element_type = Self::wrap_dimensions(element_type, layers);
        }
        self.alloc_expr(
            ExprKind::NewArray(Box::new(NewArrayExpr {
                element_type,
                dims,
                initializer,
            })),
            span,
        )
    }

    fn peek_after_annotations_is(&mut self, expected: TokenKind) -> bool {
        let cp = self.checkpoint();
        let _ = self.parse_annotations();
        let ok = self.at(expected);
        self.restore(cp);
        ok
    }

    pub(crate) fn parse_call_arguments(&mut self) -> ExprList {
        let mut args: SmallVec<[ExprId; 8]> = SmallVec::new();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LParen) {
            return ExprList::EMPTY;
        }
        if !self.at(TokenKind::RParen) {
            loop {
                if self.at_eof() || self.at(TokenKind::RParen) {
                    self.error_here_with_help(
                        "argument expected",
                        "provide an argument after the comma",
                    );
                    break;
                }
                args.push(self.parse_expr());
                if self.eat(TokenKind::Comma) {
                    continue;
                }
                if self.at(TokenKind::RParen) || self.at_eof() {
                    break;
                }
                let err_span = self.current_span();
                self.error_here_with_help(
                    "',' or ')' expected",
                    "separate arguments with `,` or close the argument list with `)`",
                );
                while !matches!(
                    self.current(),
                    TokenKind::Comma
                        | TokenKind::RParen
                        | TokenKind::Semi
                        | TokenKind::LBrace
                        | TokenKind::RBrace
                        | TokenKind::Eof
                ) {
                    let _ = self.bump();
                }
                args.push(self.alloc_expr(ExprKind::Error, err_span));
                if !self.eat(TokenKind::Comma) {
                    break;
                }
            }
        }
        let _ = self.expect_closing(TokenKind::RParen, open_span);
        self.arena.alloc_expr_list(&args)
    }

    fn is_lambda_start(&self) -> bool {
        // `x ->` or `_ ->`
        if matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore)
            && self.peek_kind(1) == TokenKind::Arrow
        {
            return true;
        }
        if !self.at(TokenKind::LParen) {
            return false;
        }
        // Scan to matching `)` and check if immediately followed by `->`.
        let mut depth = 0usize;
        let mut k = 0usize;
        loop {
            match self.peek_kind(k) {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.peek_kind(k + 1) == TokenKind::Arrow;
                    }
                }
                TokenKind::Eof | TokenKind::Semi => return false,
                // Braces inside annotation arguments can delimit array values.
                TokenKind::LBrace | TokenKind::RBrace if depth == 1 => return false,
                _ => {}
            }
            k += 1;
        }
    }

    fn parse_lambda(&mut self) -> ExprId {
        let start = self.current_span();
        if !self.version.supports_lambdas() {
            self.version_error(start, "lambda expressions", "8");
        }
        let params = if matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore) {
            let ident = self.parse_ident_or_underscore();
            LambdaParams::SingleInferred(ident)
        } else {
            self.parse_parenthesized_lambda_params()
        };
        let _ = self.expect(TokenKind::Arrow);
        let body = if self.at(TokenKind::LBrace) {
            LambdaBody::Block(self.parse_block())
        } else {
            LambdaBody::Expr(self.parse_expr())
        };
        let span = start.merge(self.prev_span());
        self.alloc_expr(
            ExprKind::Lambda(Box::new(LambdaExpr { params, body })),
            span,
        )
    }

    fn parse_parenthesized_lambda_params(&mut self) -> LambdaParams {
        let _ = self.expect(TokenKind::LParen);
        if self.eat(TokenKind::RParen) {
            return LambdaParams::Inferred(Vec::new());
        }
        // Check if inferred list `(a, b)` vs typed list `(int a, String b)` / `(var a)`
        let is_inferred = matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore)
            && matches!(self.peek_kind(1), TokenKind::Comma | TokenKind::RParen);
        if is_inferred {
            let mut idents = Vec::new();
            loop {
                idents.push(self.parse_ident_or_underscore());
                if !self.eat(TokenKind::Comma) {
                    break;
                }
            }
            let _ = self.expect(TokenKind::RParen);
            return LambdaParams::Inferred(idents);
        }

        let mut typed = Vec::new();
        loop {
            if self.at_eof() || self.at(TokenKind::RParen) {
                self.error_here_with_help(
                    "parameter expected",
                    "provide a parameter after the comma",
                );
                break;
            }
            let p_start = self.current_span();
            let modifiers: Modifiers = self.parse_variable_modifiers();
            let ty = self.parse_inferable_type();
            if matches!(ty, TypeRef::Var(_)) && !self.version.supports_lambda_var() {
                self.version_error(ty.span(), "var in lambda parameters", "11");
            }
            let varargs_annotations = self.parse_annotations();
            let is_varargs = self.eat(TokenKind::Ellipsis);
            if !varargs_annotations.is_empty() && !is_varargs {
                self.error_here_with_help(
                    "'...' expected",
                    "place the annotation before the parameter type",
                );
            }
            let name = self.parse_ident_or_underscore();
            let (extra_dims, annotated) = self.declarator_dims(&ty, is_varargs);
            self.check_varargs(is_varargs, extra_dims);
            if matches!(ty, TypeRef::Var(_)) && (is_varargs || extra_dims > 0) {
                self.error_at_with_help(
                    ty.span(),
                    "invalid 'var' parameter",
                    "remove the array dimensions or ellipsis",
                );
            }
            if let Some(first) = typed.first()
                && matches!(
                    first,
                    Param {
                        ty: TypeRef::Var(_),
                        ..
                    }
                ) != matches!(ty, TypeRef::Var(_))
            {
                self.error_at_with_help(
                    ty.span(),
                    "cannot mix 'var' and explicitly typed lambda parameters",
                    "use the same parameter syntax throughout",
                );
            }
            typed.push(Param {
                modifiers,
                extra_dims: if annotated.is_some() { 0 } else { extra_dims },
                ty: annotated.unwrap_or(ty),
                is_varargs,
                varargs_annotations,
                name,
                span: p_start.merge(self.prev_span()),
            });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let _ = self.expect(TokenKind::RParen);
        LambdaParams::Typed(typed)
    }

    fn eat_assign_op(&mut self) -> Option<AssignOp> {
        let op = match self.current() {
            TokenKind::Eq => AssignOp::Assign,
            TokenKind::PlusEq => AssignOp::AddAssign,
            TokenKind::MinusEq => AssignOp::SubAssign,
            TokenKind::StarEq => AssignOp::MulAssign,
            TokenKind::SlashEq => AssignOp::DivAssign,
            TokenKind::PercentEq => AssignOp::RemAssign,
            TokenKind::AmpEq => AssignOp::BitAndAssign,
            TokenKind::PipeEq => AssignOp::BitOrAssign,
            TokenKind::CaretEq => AssignOp::BitXorAssign,
            TokenKind::LtLtEq => AssignOp::ShlAssign,
            TokenKind::GtGtEq => AssignOp::ShrAssign,
            TokenKind::GtGtGtEq => AssignOp::UshrAssign,
            _ => return None,
        };
        let _ = self.bump();
        Some(op)
    }
}

const fn binary_op_prec(kind: TokenKind) -> Option<(BinaryOp, u8)> {
    match kind {
        TokenKind::PipePipe => Some((BinaryOp::LogOr, 1)),
        TokenKind::AmpAmp => Some((BinaryOp::LogAnd, 2)),
        TokenKind::Pipe => Some((BinaryOp::BitOr, 3)),
        TokenKind::Caret => Some((BinaryOp::BitXor, 4)),
        TokenKind::Amp => Some((BinaryOp::BitAnd, 5)),
        TokenKind::EqEq => Some((BinaryOp::Eq, 6)),
        TokenKind::BangEq => Some((BinaryOp::Ne, 6)),
        TokenKind::Lt => Some((BinaryOp::Lt, 7)),
        TokenKind::LtEq => Some((BinaryOp::Le, 7)),
        TokenKind::Gt => Some((BinaryOp::Gt, 7)),
        TokenKind::GtEq => Some((BinaryOp::Ge, 7)),
        TokenKind::LtLt => Some((BinaryOp::Shl, 8)),
        TokenKind::GtGt => Some((BinaryOp::Shr, 8)),
        TokenKind::GtGtGt => Some((BinaryOp::Ushr, 8)),
        TokenKind::Plus => Some((BinaryOp::Add, 9)),
        TokenKind::Minus => Some((BinaryOp::Sub, 9)),
        TokenKind::Star => Some((BinaryOp::Mul, 10)),
        TokenKind::Slash => Some((BinaryOp::Div, 10)),
        TokenKind::Percent => Some((BinaryOp::Rem, 10)),
        _ => None,
    }
}

const fn can_start_unary_expr(kind: TokenKind) -> bool {
    can_start_ref_cast_operand(kind)
        || matches!(
            kind,
            TokenKind::Plus | TokenKind::Minus | TokenKind::PlusPlus | TokenKind::MinusMinus
        )
}

const fn can_start_ref_cast_operand(kind: TokenKind) -> bool {
    kind.is_primitive_type()
        || matches!(
            kind,
            TokenKind::KwVoid
                | TokenKind::At
                | TokenKind::Tilde
                | TokenKind::Bang
                | TokenKind::LParen
                | TokenKind::Ident
                | TokenKind::KwThis
                | TokenKind::KwSuper
                | TokenKind::KwNew
                | TokenKind::KwSwitch
                | TokenKind::IntLiteral
                | TokenKind::FloatLiteral
                | TokenKind::CharLiteral
                | TokenKind::StringLiteral
                | TokenKind::TextBlock
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::KwNull
        )
}

fn expr_to_qualified_name(arena: &AstArena, expr_id: ExprId) -> Option<QualifiedName> {
    let mut parts = Vec::new();
    let mut current = expr_id;
    while let ExprKind::FieldAccess { receiver, name } = &arena.expr(current).kind {
        parts.push(*name);
        current = *receiver;
    }
    let ExprKind::Ident(id) = &arena.expr(current).kind else {
        return None;
    };
    parts.push(*id);
    parts.reverse();
    Some(QualifiedName {
        parts,
        span: arena.expr_span(expr_id),
    })
}

fn type_ref_has_annotations(ty: &TypeRef) -> bool {
    match ty {
        TypeRef::Primitive { annotations, .. } => !annotations.is_empty(),
        TypeRef::Named { segments, .. } => segments.iter().any(|s| !s.annotations.is_empty()),
        TypeRef::Array {
            element,
            annotations,
            ..
        } => !annotations.is_empty() || type_ref_has_annotations(element),
        _ => false,
    }
}

fn expr_to_type_ref(arena: &AstArena, expr_id: ExprId) -> Option<TypeRef> {
    let qn = expr_to_qualified_name(arena, expr_id)?;
    let segments = qn
        .parts
        .into_iter()
        .map(|name| TypeSegment {
            annotations: Vec::new(),
            name,
            type_args: None,
        })
        .collect();
    Some(TypeRef::Named {
        segments,
        span: qn.span,
    })
}

fn literal_decode_help(msg: &str) -> &'static str {
    if msg.contains("empty character") {
        "character literals must contain exactly one character (use `\"\"` for an empty string)"
    } else if msg.contains("unclosed character") {
        "character literals hold a single UTF-16 char; use double quotes `\"...\"` for a `String`"
    } else if msg.contains("illegal escape") {
        "use a valid Java escape sequence (`\\n`, `\\t`, `\\r`, `\\b`, `\\f`, `\\\\`, `\\\"`, `\\'`, or octal/Unicode)"
    } else if msg.contains("\\s") {
        "compile with `--release 15` or `-source 15` (or higher) to use `\\s` escapes"
    } else {
        "check the literal syntax and escape sequences"
    }
}
