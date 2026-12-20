//! Statement, block, switch, pattern, and try-with-resources parsing.

use crate::ast::{
    Block, CatchClause, EnhancedForStmt, ExplicitConstructorCallStmt, ExprId, ExprKind, ForInit,
    ForStmt, LocalVarDecl, Pattern, Stmt, StmtId, StmtList, SwitchArm, SwitchArmBody, SwitchBlock,
    SwitchLabel, SynchronizedStmt, TryResource, TryStmt, TypeRef, VarDeclarator,
};
use crate::lexer::TokenKind;
use crate::parser::Parser;
use smallvec::SmallVec;

impl Parser<'_> {
    pub(crate) fn parse_block(&mut self) -> Block {
        let start = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return Block {
                stmts: StmtList::EMPTY,
                span: start,
            };
        }
        let mut stmts: SmallVec<[StmtId; 16]> = SmallVec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let pos_before = self.pos;
            stmts.push(self.parse_block_stmt());
            if self.pos == pos_before {
                let err_span = self.current_span();
                self.error_here_with_help(
                    "statement expected",
                    "provide a valid statement or remove the unexpected token",
                );
                self.sync_to_next_stmt();
                stmts.push(self.alloc_stmt(Stmt::Error(err_span)));
            }
        }
        let _ = self.expect_closing(TokenKind::RBrace, start);
        let stmts = self.arena.alloc_stmt_list(&stmts);
        Block {
            stmts,
            span: start.merge(self.prev_span()),
        }
    }

    pub(crate) fn parse_block_stmt(&mut self) -> StmtId {
        // Local type declarations (`class`, `interface`, `enum`, `record`, annotated/modified local types)
        if self.is_local_type_decl_start() {
            let mods = self.parse_modifiers();
            if self.version.feature() < 16
                && matches!(self.current(), TokenKind::KwEnum | TokenKind::KwInterface)
            {
                self.version_error(self.current_span(), "local enums and interfaces", "16");
            }
            let decl = self.parse_type_decl_with_modifiers(mods);
            return self.alloc_stmt(Stmt::LocalType(Box::new(decl)));
        }

        // Local variable declaration (`final`, `@Ann`, `var x =`, `int x =`, `List<T> x =`, `A.B[] x;`)
        if self.is_local_var_decl_start() {
            let decl = self.parse_local_var_decl(true);
            let span = decl.span;
            let id = self.arena.alloc_local_var(decl);
            return self.alloc_stmt(Stmt::LocalVar(id, span));
        }

        self.parse_stmt()
    }

    pub(crate) fn parse_stmt(&mut self) -> StmtId {
        crate::grow_stack(|| self.parse_stmt_inner())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "statement parser dispatches all JLS §14 statements including switch, try-with-resources, and local types"
    )]
    fn parse_stmt_inner(&mut self) -> StmtId {
        let start = self.current_span();
        match self.current() {
            TokenKind::LBrace => {
                let block = self.parse_block();
                self.alloc_stmt(Stmt::Block(block))
            }
            TokenKind::Semi => {
                let _ = self.bump();
                self.alloc_stmt(Stmt::Empty(start))
            }
            TokenKind::KwIf => {
                let _ = self.bump();
                let _ = self.expect(TokenKind::LParen);
                let cond = self.parse_expr();
                let _ = self.expect(TokenKind::RParen);
                let then_branch = self.parse_stmt();
                let else_branch = self.eat(TokenKind::KwElse).then(|| self.parse_stmt());
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::If {
                    cond,
                    then_branch,
                    else_branch,
                    span,
                })
            }
            TokenKind::KwWhile => {
                let _ = self.bump();
                let _ = self.expect(TokenKind::LParen);
                let cond = self.parse_expr();
                let _ = self.expect(TokenKind::RParen);
                let body = self.parse_stmt();
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::While { cond, body, span })
            }
            TokenKind::KwDo => {
                let _ = self.bump();
                let body = self.parse_stmt();
                let _ = self.expect(TokenKind::KwWhile);
                let _ = self.expect(TokenKind::LParen);
                let cond = self.parse_expr();
                let _ = self.expect(TokenKind::RParen);
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::DoWhile { body, cond, span })
            }
            TokenKind::KwFor => self.parse_for_stmt(),
            TokenKind::KwSwitch => {
                let sw = self.parse_switch_block();
                self.alloc_stmt(Stmt::Switch(Box::new(sw)))
            }
            TokenKind::KwTry => self.parse_try_stmt(),
            TokenKind::KwSynchronized => {
                let _ = self.bump();
                let _ = self.expect(TokenKind::LParen);
                let expr = self.parse_expr();
                let _ = self.expect(TokenKind::RParen);
                let body = self.parse_block();
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Synchronized(Box::new(SynchronizedStmt {
                    expr,
                    body,
                    span,
                })))
            }
            TokenKind::KwReturn => {
                let _ = self.bump();
                let value = if self.at(TokenKind::Semi) {
                    None
                } else {
                    Some(self.parse_expr())
                };
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Return { value, span })
            }
            TokenKind::KwThrow => {
                let _ = self.bump();
                let value = self.parse_expr();
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Throw { value, span })
            }
            TokenKind::KwBreak => {
                let _ = self.bump();
                let label = self.at(TokenKind::Ident).then(|| self.parse_ident());
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Break { label, span })
            }
            TokenKind::KwContinue => {
                let _ = self.bump();
                let label = self.at(TokenKind::Ident).then(|| self.parse_ident());
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Continue { label, span })
            }
            TokenKind::KwAssert => {
                let _ = self.bump();
                let cond = self.parse_expr();
                let message = self.eat(TokenKind::Colon).then(|| self.parse_expr());
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Assert {
                    cond,
                    message,
                    span,
                })
            }
            // Explicit constructor invocation: `this(...)`, `super(...)`, `<T>this(...)`, `<T>super(...)`
            TokenKind::KwThis if self.peek_kind(1) == TokenKind::LParen => {
                let _ = self.bump();
                let args = self.parse_call_arguments();
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::ExplicitConstructorCall(Box::new(
                    ExplicitConstructorCallStmt {
                        qualifier: None,
                        type_args: Vec::new(),
                        is_super: false,
                        args,
                        span,
                    },
                )))
            }
            TokenKind::KwSuper if self.peek_kind(1) == TokenKind::LParen => {
                let _ = self.bump();
                let args = self.parse_call_arguments();
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::ExplicitConstructorCall(Box::new(
                    ExplicitConstructorCallStmt {
                        qualifier: None,
                        type_args: Vec::new(),
                        is_super: true,
                        args,
                        span,
                    },
                )))
            }
            TokenKind::Lt => {
                let cp = self.checkpoint();
                let type_args = self.parse_type_arguments();
                if (self.at(TokenKind::KwThis) || self.at(TokenKind::KwSuper))
                    && self.peek_kind(1) == TokenKind::LParen
                {
                    let is_super = self.at(TokenKind::KwSuper);
                    let _ = self.bump();
                    let args = self.parse_call_arguments();
                    let _ = self.expect(TokenKind::Semi);
                    let span = start.merge(self.prev_span());
                    return self.alloc_stmt(Stmt::ExplicitConstructorCall(Box::new(
                        ExplicitConstructorCallStmt {
                            qualifier: None,
                            type_args,
                            is_super,
                            args,
                            span,
                        },
                    )));
                }
                self.restore(cp);
                self.parse_expr_stmt()
            }
            // Labeled statement: `label: stmt`
            TokenKind::Ident if self.peek_kind(1) == TokenKind::Colon => {
                let label = self.parse_ident();
                let _ = self.bump(); // `:`
                let stmt = self.parse_stmt();
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Labeled { label, stmt, span })
            }
            // `yield expr;` (Java 14+): not a method call `yield(x)` or assignment `yield = x`
            TokenKind::Ident if self.is_yield_stmt_start() => {
                let _ = self.bump();
                if !self.version.supports_switch_expressions() {
                    self.version_error(start, "switch expressions / yield", "14");
                }
                let value = self.parse_expr();
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                self.alloc_stmt(Stmt::Yield { value, span })
            }
            _ => self.parse_expr_stmt(),
        }
    }

    fn is_yield_stmt_start(&self) -> bool {
        if !self.is_contextual("yield") {
            return false;
        }
        match self.peek_kind(1) {
            // Before switch expressions, yield(...) can be an ordinary call.
            TokenKind::LParen if !self.version.supports_switch_expressions() => return false,
            // Distinguish a postfix statement from a yielded prefix increment.
            TokenKind::PlusPlus | TokenKind::MinusMinus => {
                return self.peek_kind(2) != TokenKind::Semi;
            }
            _ => {}
        }
        !matches!(
            self.peek_kind(1),
            TokenKind::Semi
                | TokenKind::Eq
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
                | TokenKind::Dot
                | TokenKind::LBracket
                | TokenKind::ColonColon
        )
    }

    fn parse_expr_stmt(&mut self) -> StmtId {
        let start = self.current_span();
        let expr = self.parse_expr();

        // Check for qualified explicit superclass constructor call `qual.super(...)` or `qual.<T>super(...)`
        if self.at(TokenKind::Dot) {
            let cp = self.checkpoint();
            let _ = self.bump();
            let type_args = if self.at(TokenKind::Lt) {
                self.parse_type_arguments()
            } else {
                Vec::new()
            };
            if self.eat(TokenKind::KwSuper) && self.at(TokenKind::LParen) {
                let args = self.parse_call_arguments();
                let _ = self.expect(TokenKind::Semi);
                let span = start.merge(self.prev_span());
                return self.alloc_stmt(Stmt::ExplicitConstructorCall(Box::new(
                    ExplicitConstructorCallStmt {
                        qualifier: Some(expr),
                        type_args,
                        is_super: true,
                        args,
                        span,
                    },
                )));
            }
            self.restore(cp);
        }

        let _ = self.expect(TokenKind::Semi);
        let span = start.merge(self.prev_span());
        self.alloc_stmt(Stmt::Expr(expr, span))
    }

    fn parse_for_stmt(&mut self) -> StmtId {
        let start = self.current_span();
        let _ = self.expect(TokenKind::KwFor);
        let open_paren = self.current_span();
        if !self.expect(TokenKind::LParen) {
            return self.alloc_stmt(Stmt::Error(start.merge(self.prev_span())));
        }

        // Speculatively check for enhanced for-each: `for (Mods Type name[][] : iterable)`
        if self.is_enhanced_for_start() {
            let modifiers = self.parse_variable_modifiers();
            let ty = self.parse_inferable_type();
            let name = self.parse_ident_or_underscore();
            let (extra_dims, annotated) = self.declarator_dims(&ty, false);
            if matches!(ty, TypeRef::Var(_)) && extra_dims > 0 {
                self.error_at_with_help(
                    ty.span(),
                    "invalid 'var' declarator",
                    "remove the array dimensions",
                );
            }
            let _ = self.expect(TokenKind::Colon);
            let iterable = self.parse_expr();
            let _ = self.expect_closing(TokenKind::RParen, open_paren);
            if !self.version.supports_generics() {
                self.version_error(start, "for-each loops", "5");
            }
            let body = self.parse_stmt();
            let span = start.merge(self.prev_span());
            return self.alloc_stmt(Stmt::EnhancedFor(Box::new(EnhancedForStmt {
                modifiers,
                extra_dims: if annotated.is_some() { 0 } else { extra_dims },
                ty: annotated.unwrap_or(ty),
                name,
                iterable,
                body,
                span,
            })));
        }

        let init = if self.at(TokenKind::Semi) {
            None
        } else if self.is_local_var_decl_start() {
            Some(ForInit::LocalVar(self.parse_local_var_decl(false)))
        } else {
            let mut exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
            exprs.push(self.parse_expr());
            while self.eat(TokenKind::Comma) {
                exprs.push(self.parse_expr());
            }
            Some(ForInit::Exprs(self.arena.alloc_expr_list(&exprs)))
        };
        let _ = self.expect(TokenKind::Semi);

        let cond = if self.at(TokenKind::Semi) {
            None
        } else {
            Some(self.parse_expr())
        };
        let _ = self.expect(TokenKind::Semi);

        let mut update_buf: SmallVec<[ExprId; 4]> = SmallVec::new();
        if !self.at(TokenKind::RParen) {
            update_buf.push(self.parse_expr());
            while self.eat(TokenKind::Comma) {
                update_buf.push(self.parse_expr());
            }
        }
        let update = self.arena.alloc_expr_list(&update_buf);
        let _ = self.expect_closing(TokenKind::RParen, open_paren);
        let body = self.parse_stmt();
        let span = start.merge(self.prev_span());
        self.alloc_stmt(Stmt::For(Box::new(ForStmt {
            init,
            cond,
            update,
            body,
            span,
        })))
    }

    fn is_enhanced_for_start(&mut self) -> bool {
        let cp = self.checkpoint();
        let _ = self.parse_modifiers();
        let _ = self.parse_inferable_type();
        let ok = if matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore) {
            let _ = self.bump();
            let _ = self.parse_extra_array_dims();
            self.at(TokenKind::Colon)
        } else {
            false
        };
        self.restore(cp);
        ok
    }

    fn parse_resource_access(&mut self) -> ExprId {
        if !self.version.supports_modules() {
            self.version_error(self.current_span(), "variables in try-with-resources", "9");
        }
        let resource = self.parse_expr();
        if !matches!(
            self.arena.expr(resource).kind,
            ExprKind::Ident(_) | ExprKind::FieldAccess { .. } | ExprKind::Error
        ) {
            self.error_at_with_help(
                            self.arena.expr_span(resource),
                            "the try-with-resources resource must be a variable declaration or a variable access",
                            "declare a resource variable and use this expression as its initializer",
                        );
        }
        resource
    }

    fn parse_try_stmt(&mut self) -> StmtId {
        let start = self.current_span();
        let _ = self.expect(TokenKind::KwTry);
        let mut resources = Vec::new();
        if self.eat(TokenKind::LParen) {
            if !self.version.supports_java7_features() {
                self.version_error(start, "try-with-resources", "7");
            }
            while !self.at(TokenKind::RParen) && !self.at_eof() {
                let r_start = self.current_span();
                if self.is_try_resource_var_decl() {
                    let modifiers = self.parse_variable_modifiers();
                    let ty = self.parse_inferable_type();
                    let name = self.parse_ident_or_underscore();
                    let (extra, annotated) = self.declarator_dims(&ty, false);
                    if matches!(ty, TypeRef::Var(_)) && extra > 0 {
                        self.error_at_with_help(
                            ty.span(),
                            "invalid 'var' declarator",
                            "remove the array dimensions",
                        );
                    }
                    let ty = annotated.unwrap_or_else(|| {
                        ty.wrap_array_dims(extra, r_start.merge(self.prev_span()))
                    });
                    let _ = self.expect(TokenKind::Eq);
                    let init = self.parse_expr();
                    resources.push(TryResource::VarDecl {
                        modifiers,
                        ty,
                        name,
                        init,
                        span: r_start.merge(self.prev_span()),
                    });
                } else {
                    resources.push(TryResource::Expr(self.parse_resource_access()));
                }
                if !self.eat(TokenKind::Semi) {
                    break;
                }
            }
            let _ = self.expect(TokenKind::RParen);
        }

        let body_opened = self.at(TokenKind::LBrace);
        let body = self.parse_block();
        let mut catches = Vec::new();
        while self.eat(TokenKind::KwCatch) {
            let c_start = self.prev_span();
            if !self.expect(TokenKind::LParen) {
                break;
            }
            let modifiers = self.parse_variable_modifiers();
            let first_ty = self.parse_class_or_interface_type();
            let ty = if self.at(TokenKind::Pipe) {
                if !self.version.supports_java7_features() {
                    self.version_error(self.current_span(), "multi-catch statement", "7");
                }
                let mut union = vec![first_ty];
                while self.eat(TokenKind::Pipe) {
                    union.push(self.parse_class_or_interface_type());
                }
                let u_span = union
                    .first()
                    .map_or(c_start, TypeRef::span)
                    .merge(self.prev_span());
                TypeRef::Union(union, u_span)
            } else {
                first_ty
            };
            let name = self.parse_ident_or_underscore();
            let _ = self.expect(TokenKind::RParen);
            let catch_body = self.parse_block();
            catches.push(CatchClause {
                modifiers,
                ty,
                name,
                body: catch_body,
                span: c_start.merge(self.prev_span()),
            });
        }

        let finally = self.eat(TokenKind::KwFinally).then(|| self.parse_block());

        if body_opened && resources.is_empty() && catches.is_empty() && finally.is_none() {
            self.error_at_with_help(
                start,
                "'try' without 'catch', 'finally' or resource declarations",
                "add a `catch (...) { ... }` block, a `finally { ... }` block, or a resource declaration `try (...)`",
            );
        }

        let span = start.merge(self.prev_span());
        self.alloc_stmt(Stmt::Try(Box::new(TryStmt {
            resources,
            body,
            catches,
            finally,
            span,
        })))
    }

    fn is_try_resource_var_decl(&mut self) -> bool {
        let cp = self.checkpoint();
        let _ = self.parse_modifiers();
        let _ = self.parse_inferable_type();
        let ok = if matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore) {
            let _ = self.bump();
            let _ = self.parse_extra_array_dims();
            self.at(TokenKind::Eq)
        } else {
            false
        };
        self.restore(cp);
        ok
    }

    #[expect(
        clippy::too_many_lines,
        reason = "switch parser handles both classic colon labels and Java 14+ rule/pattern/when arms"
    )]
    pub(crate) fn parse_switch_block(&mut self) -> SwitchBlock {
        let start = self.current_span();
        let _ = self.expect(TokenKind::KwSwitch);
        let _ = self.expect(TokenKind::LParen);
        let selector = self.parse_expr();
        let _ = self.expect(TokenKind::RParen);
        let open_span = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return SwitchBlock {
                selector,
                arms: Vec::new(),
                is_rule_style: false,
                span: start.merge(self.prev_span()),
            };
        }

        let mut arms = Vec::new();
        let mut is_rule_style = false;
        let mut style_known = false;

        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let arm_start = self.current_span();
            let mut labels = Vec::new();
            let mut guard: Option<ExprId> = None;

            if self.eat(TokenKind::KwDefault) {
                labels.push(SwitchLabel::Default(self.prev_span()));
            } else if self.eat(TokenKind::KwCase) {
                loop {
                    if self.eat(TokenKind::KwNull) {
                        if !self.version.supports_pattern_switch() {
                            self.version_error(self.prev_span(), "null in switch", "21");
                        }
                        labels.push(SwitchLabel::Null(self.prev_span()));
                    } else if self.eat(TokenKind::KwDefault) {
                        if !matches!(labels.as_slice(), [SwitchLabel::Null(_)])
                            || self.at(TokenKind::Comma)
                        {
                            self.error_at_with_help(
                                self.prev_span(),
                                "default label not allowed here",
                                "use a standalone default label or combine it with null",
                            );
                        }
                        labels.push(SwitchLabel::Default(self.prev_span()));
                    } else if self.is_switch_pattern_start() {
                        let start = self.current_span();
                        let pat = self.parse_pattern();
                        if !self.version.supports_pattern_switch()
                            && !matches!(pat, Pattern::Record { .. })
                        {
                            self.version_error(start, "patterns in switch", "21");
                        }
                        labels.push(SwitchLabel::Pattern(pat));
                    } else {
                        labels.push(SwitchLabel::Expr(self.parse_switch_condition()));
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                    if !self.version.supports_switch_expressions() {
                        self.version_error(self.prev_span(), "multiple case labels", "14");
                    }
                }
                if self.is_contextual("when") {
                    let when_span = self.current_span();
                    let _ = self.bump();
                    if !self.version.supports_pattern_switch() {
                        self.version_error(when_span, "guarded patterns in switch", "21");
                    }
                    guard = Some(self.parse_switch_guard());
                }
            } else {
                self.error_here_with_help(
                    "'case' or 'default' expected",
                    "add a `case <value>:` / `case <value> ->` or `default` branch inside the `switch` body",
                );
                self.sync_to_switch_label();
                continue;
            }

            if self.eat(TokenKind::Arrow) {
                if !self.version.supports_switch_expressions() {
                    self.version_error(self.prev_span(), "switch rules", "14");
                }
                if style_known && !is_rule_style {
                    self.error_here_with_help(
                        "different case kinds used in the switch",
                        "use either arrow rules (`case X -> ...`) or colon labels (`case X: ...`) consistently within the same `switch`",
                    );
                }
                is_rule_style = true;
                style_known = true;

                let body = if self.at(TokenKind::LBrace) {
                    SwitchArmBody::Block(self.parse_block())
                } else if self.eat(TokenKind::KwThrow) {
                    let t_start = self.prev_span();
                    let val = self.parse_expr();
                    let _ = self.expect(TokenKind::Semi);
                    SwitchArmBody::Throw(val, t_start.merge(self.prev_span()))
                } else {
                    let val = self.parse_expr();
                    let _ = self.expect(TokenKind::Semi);
                    SwitchArmBody::Expr(val)
                };
                arms.push(SwitchArm {
                    labels,
                    guard,
                    body,
                    span: arm_start.merge(self.prev_span()),
                });
            } else {
                let _ = self.expect(TokenKind::Colon);
                if style_known && is_rule_style {
                    self.error_here_with_help(
                        "different case kinds used in the switch",
                        "use either arrow rules (`case X -> ...`) or colon labels (`case X: ...`) consistently within the same `switch`",
                    );
                }
                is_rule_style = false;
                style_known = true;

                let mut stmts: SmallVec<[StmtId; 16]> = SmallVec::new();
                while !self.at(TokenKind::KwCase)
                    && !self.at(TokenKind::KwDefault)
                    && !self.at(TokenKind::RBrace)
                    && !self.at_eof()
                {
                    let pos_before = self.pos;
                    stmts.push(self.parse_block_stmt());
                    if self.pos == pos_before {
                        self.sync_to_next_stmt();
                    }
                }
                let stmts = self.arena.alloc_stmt_list(&stmts);
                arms.push(SwitchArm {
                    labels,
                    guard,
                    body: SwitchArmBody::Stmts(stmts),
                    span: arm_start.merge(self.prev_span()),
                });
            }
        }

        let _ = self.expect_closing(TokenKind::RBrace, open_span);
        SwitchBlock {
            selector,
            arms,
            is_rule_style,
            span: start.merge(self.prev_span()),
        }
    }

    pub(crate) fn is_switch_pattern_start(&mut self) -> bool {
        if self.at(TokenKind::KwUnderscore) {
            return true;
        }
        if self.at(TokenKind::KwFinal) || self.at(TokenKind::At) {
            return true;
        }
        let cp = self.checkpoint();
        let mods = self.parse_modifiers();
        let has_mods = !mods.flags.is_empty() || !mods.annotations.is_empty();
        if has_mods {
            self.restore(cp);
            return true;
        }
        if !self.at(TokenKind::Ident) && !self.current().is_primitive_type() {
            self.restore(cp);
            return false;
        }
        let ty = self.parse_inferable_type();
        let is_pat = !matches!(ty, TypeRef::Error(_))
            && matches!(
                self.current(),
                TokenKind::Ident | TokenKind::KwUnderscore | TokenKind::LParen
            );
        self.restore(cp);
        is_pat
    }

    /// Parse a Java pattern (`Type name`, `Type _`, `Record(p1, p2)`, `_`).
    pub(crate) fn parse_pattern(&mut self) -> Pattern {
        self.parse_pattern_inner(false)
    }

    fn parse_pattern_inner(&mut self, component: bool) -> Pattern {
        let start = self.current_span();
        if self.eat(TokenKind::KwUnderscore) {
            if !self.version.supports_unnamed_variables() {
                self.version_error(start, "unnamed patterns", "22");
            } else if !component {
                self.error_at_with_help(
                    start,
                    "underscore not allowed here",
                    "use an explicit type with the unnamed binding",
                );
            }
            return Pattern::Unnamed(start);
        }

        let modifiers = self.parse_variable_modifiers();
        let ty = if component {
            self.parse_inferable_type()
        } else {
            self.parse_reference_type()
        };

        // Record deconstruction pattern: `Point(int x, var y)`
        if self.eat(TokenKind::LParen) {
            if !modifiers.flags.is_empty() {
                self.error_at_with_help(
                    modifiers.span,
                    "modifiers not allowed on record patterns",
                    "remove modifiers from the record pattern; apply them to component variables instead",
                );
            }
            if !modifiers.annotations.is_empty() {
                self.error_at_with_help(
                    modifiers.span,
                    "annotations not allowed on record patterns",
                    "annotate the component variables instead",
                );
            }
            if !self.version.supports_pattern_switch() {
                self.version_error(start, "record patterns", "21");
            }
            let mut components = Vec::new();
            if !self.at(TokenKind::RParen) {
                loop {
                    if self.at_eof() || self.at(TokenKind::RParen) {
                        break;
                    }
                    let Some(component) = self.nested(|p| p.parse_pattern_inner(true)) else {
                        break;
                    };
                    components.push(component);
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
            }
            let _ = self.expect(TokenKind::RParen);
            return Pattern::Record {
                ty,
                components,
                span: start.merge(self.prev_span()),
            };
        }

        let name = if self.eat(TokenKind::KwUnderscore) {
            if !self.version.supports_unnamed_variables() {
                self.version_error(self.prev_span(), "unnamed patterns", "22");
            }
            None
        } else {
            Some(self.parse_ident())
        };
        Pattern::Type {
            modifiers,
            ty,
            name,
            span: start.merge(self.prev_span()),
        }
    }

    pub(crate) fn parse_local_var_decl(&mut self, expect_semi: bool) -> LocalVarDecl {
        let start = self.current_span();
        let modifiers = self.parse_variable_modifiers();
        let mut ty = self.parse_inferable_type();
        let mut declarators = Vec::new();
        loop {
            let name = self.parse_ident_or_underscore();
            let d_start = name.span;
            let dims = self.parse_declarator_dimensions(&ty, false);
            let mut extra_dims = u8::try_from(dims.len()).unwrap_or(u8::MAX);
            if matches!(ty, TypeRef::Var(_)) && (extra_dims != 0 || !declarators.is_empty()) {
                self.error_at_with_help(
                    name.span,
                    "invalid 'var' declarator",
                    "declare one variable without array dimensions",
                );
            }
            let init = self
                .eat(TokenKind::Eq)
                .then(|| self.parse_var_initializer());
            let mut annotated_ty = None;
            if dims.iter().any(|(anns, _)| !anns.is_empty()) {
                if declarators.is_empty() && !self.at(TokenKind::Comma) {
                    ty = Self::wrap_dimensions(ty, dims);
                } else {
                    // Grouped locals (including `for` initializers) share the unmodified
                    // base `ty`. Attach each declarator's own annotated array type directly
                    // to that `VarDeclarator` rather than polluting `modifiers.annotations`.
                    annotated_ty = Some(Box::new(Self::wrap_dimensions(ty.clone(), dims)));
                }
                extra_dims = 0;
            }
            if name.name == "_" && self.version.supports_unnamed_variables() && init.is_none() {
                self.error_at_with_help(
                    name.span,
                    "unnamed variable requires an initializer",
                    "supply an initializer for the unnamed variable",
                );
            }
            declarators.push(VarDeclarator {
                name,
                extra_dims,
                annotated_ty,
                init,
                span: d_start.merge(self.prev_span()),
            });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        if expect_semi {
            let _ = self.expect(TokenKind::Semi);
        }
        LocalVarDecl {
            modifiers,
            ty,
            declarators,
            span: start.merge(self.prev_span()),
        }
    }

    fn is_local_type_decl_start(&mut self) -> bool {
        if self.is_type_keyword_here() {
            return true;
        }
        if matches!(
            self.current(),
            TokenKind::KwAbstract
                | TokenKind::KwFinal
                | TokenKind::KwStrictfp
                | TokenKind::At
                | TokenKind::KwPublic
                | TokenKind::KwProtected
                | TokenKind::KwPrivate
                | TokenKind::KwStatic
        ) || self.is_contextual("sealed")
            || self.is_contextual("non")
        {
            let cp = self.checkpoint();
            let _ = self.parse_modifiers();
            let is_ty = self.is_type_keyword_here();
            self.restore(cp);
            return is_ty;
        }
        false
    }

    fn is_local_var_decl_start(&mut self) -> bool {
        if self.at(TokenKind::KwFinal) || self.at(TokenKind::At) {
            return true;
        }
        if self.current().is_primitive_type() {
            // Fast path: `int x` / `int _` (avoids checkpointing & allocating `TypeRef`).
            if matches!(
                self.peek_kind(1),
                TokenKind::Ident | TokenKind::KwUnderscore
            ) {
                return true;
            }
            // Distinguish `int[] x = ...;` from `int.class` or `int[].class`!
            if self.peek_kind(1) == TokenKind::Dot {
                return false;
            }
            let cp = self.checkpoint();
            let _ = self.parse_inferable_type();
            let is_var = matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore);
            self.restore(cp);
            return is_var;
        }
        if self.at(TokenKind::Ident) {
            // Fast zero-alloc lookahead across `Ident (. Ident)*`: rejects `foo(...)`, `obj.foo()`,
            // `a.b.c = 1`, `arr[i] = 1`, `foo++`, `foo: ...`, etc. without allocating any `TypeRef`.
            let mut k = 1usize;
            while self.peek_kind(k) == TokenKind::Dot && self.peek_kind(k + 1) == TokenKind::Ident {
                k += 2;
            }
            match self.peek_kind(k) {
                TokenKind::LParen
                | TokenKind::Eq
                | TokenKind::Semi
                | TokenKind::Colon
                | TokenKind::PlusPlus
                | TokenKind::MinusMinus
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
                | TokenKind::GtGtGtEq => return false,
                TokenKind::Dot if self.peek_kind(k + 1) != TokenKind::At => return false,
                TokenKind::LBracket => {
                    if !matches!(self.peek_kind(k + 1), TokenKind::RBracket | TokenKind::At) {
                        return false;
                    }
                }
                TokenKind::Ident | TokenKind::KwUnderscore => {
                    // `Type name = ...;` / `Type name;` / `Type name, ...;` / `Type name : ...`
                    if matches!(
                        self.peek_kind(k + 1),
                        TokenKind::Eq | TokenKind::Semi | TokenKind::Comma | TokenKind::Colon
                    ) {
                        // Don't confuse `yield x;` with a variable declaration `yield x;`!
                        if self.is_yield_stmt_start() && self.version.supports_switch_expressions()
                        {
                            return false;
                        }
                        return true;
                    }
                }
                _ => {}
            }
            // Don't confuse `yield x;` with a variable declaration `yield x;`!
            if self.is_yield_stmt_start() && self.version.supports_switch_expressions() {
                return false;
            }
            let cp = self.checkpoint();
            let ty = self.parse_inferable_type();
            let ok = !matches!(ty, TypeRef::Error(_))
                && matches!(self.current(), TokenKind::Ident | TokenKind::KwUnderscore)
                && {
                    let _ = self.bump();
                    let _ = self.parse_extra_array_dims();
                    matches!(
                        self.current(),
                        TokenKind::Eq | TokenKind::Semi | TokenKind::Comma | TokenKind::Colon
                    )
                };
            self.restore(cp);
            return ok;
        }
        false
    }
}
