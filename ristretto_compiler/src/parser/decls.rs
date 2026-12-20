//! Type, member, enum, record, annotation interface, and JPMS module declaration parsing.

use crate::ast::{
    AnnotationTypeDecl, ClassDecl, CompactConstructorDecl, ConstructorDecl, EnumConstant, EnumDecl,
    FieldDecl, InterfaceDecl, MemberDecl, MethodDecl, ModifierFlags, Modifiers, ModuleDecl,
    ModuleDirective, Param, ReceiverParam, RecordComponent, RecordDecl, TypeDecl, TypeRef,
    VarDeclarator,
};
use crate::lexer::TokenKind;
use crate::parser::Parser;

/// Enclosing declaration context for member parsing.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum BodyKind {
    /// Ordinary class, interface, enum, anonymous class, or compact source file.
    Class,
    /// Annotation interface (`@interface`) permitting `default` element values.
    Annotation,
    /// Record declaration permitting compact constructors.
    Record,
}

impl Parser<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "Parses all five JPMS module-info.java directives (requires/exports/opens/uses/provides)"
    )]
    pub(crate) fn parse_module_decl(&mut self) -> ModuleDecl {
        let start = self.current_span();
        let annotations = self.parse_annotations();
        let is_open = if self.is_contextual("open") {
            let _ = self.bump();
            true
        } else {
            false
        };
        if self.is_contextual("module") {
            let _ = self.bump();
        } else {
            self.error_here_with_help(
                "'module' expected",
                "declare a module with `module <name> { ... }`",
            );
        }
        if !self.version.supports_modules() {
            self.version_error(start, "modules", "9");
        }
        let name = self.parse_qualified_name();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return ModuleDecl {
                annotations,
                is_open,
                name,
                directives: Vec::new(),
                span: start.merge(self.prev_span()),
            };
        }
        let mut directives = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let d_start = self.current_span();
            if self.is_contextual("requires") {
                let _ = self.bump();
                let mut is_transitive = false;
                let mut is_static = false;
                loop {
                    if self.is_contextual("transitive")
                        && !matches!(self.peek_kind(1), TokenKind::Semi | TokenKind::Dot)
                    {
                        if is_transitive {
                            self.error_here_with_help(
                                "repeated modifier",
                                "remove the duplicate `transitive`",
                            );
                        }
                        is_transitive = true;
                        let _ = self.bump();
                    } else if self.eat(TokenKind::KwStatic) {
                        if is_static {
                            self.error_at_with_help(
                                self.prev_span(),
                                "repeated modifier",
                                "remove the duplicate `static`",
                            );
                        }
                        is_static = true;
                    } else {
                        break;
                    }
                }
                let module = self.parse_qualified_name();
                let _ = self.expect(TokenKind::Semi);
                directives.push(ModuleDirective::Requires {
                    is_transitive,
                    is_static,
                    module,
                    span: d_start.merge(self.prev_span()),
                });
            } else if self.is_contextual("exports") {
                let _ = self.bump();
                let package = self.parse_qualified_name();
                let mut to = Vec::new();
                if self.is_contextual("to") {
                    let _ = self.bump();
                    loop {
                        to.push(self.parse_qualified_name());
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                }
                let _ = self.expect(TokenKind::Semi);
                directives.push(ModuleDirective::Exports {
                    package,
                    to,
                    span: d_start.merge(self.prev_span()),
                });
            } else if self.is_contextual("opens") {
                let _ = self.bump();
                let package = self.parse_qualified_name();
                let mut to = Vec::new();
                if self.is_contextual("to") {
                    let _ = self.bump();
                    loop {
                        to.push(self.parse_qualified_name());
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                }
                let _ = self.expect(TokenKind::Semi);
                directives.push(ModuleDirective::Opens {
                    package,
                    to,
                    span: d_start.merge(self.prev_span()),
                });
            } else if self.is_contextual("uses") {
                let _ = self.bump();
                let service = self.parse_qualified_name();
                let _ = self.expect(TokenKind::Semi);
                directives.push(ModuleDirective::Uses {
                    service,
                    span: d_start.merge(self.prev_span()),
                });
            } else if self.is_contextual("provides") {
                let _ = self.bump();
                let service = self.parse_qualified_name();
                let has_with = self.is_contextual("with");
                if has_with {
                    let _ = self.bump();
                } else {
                    self.error_here_with_help(
                        "'with' expected",
                        "specify at least one implementation class after `with`, e.g., `provides Service with Impl;`",
                    );
                }
                let mut with = Vec::new();
                loop {
                    with.push(self.parse_qualified_name());
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                let _ = self.expect(TokenKind::Semi);
                if !has_with {
                    continue;
                }
                directives.push(ModuleDirective::Provides {
                    service,
                    with,
                    span: d_start.merge(self.prev_span()),
                });
            } else {
                self.error_here_with_help(
                    "module directive expected",
                    "expected `requires`, `exports`, `opens`, `uses`, or `provides`",
                );
                // Consume an unknown directive's terminator with the bad name.
                if self.bump().kind != TokenKind::Semi {
                    let _ = self.eat(TokenKind::Semi);
                }
            }
        }
        let _ = self.expect_closing(TokenKind::RBrace, open_span);
        ModuleDecl {
            annotations,
            is_open,
            name,
            directives,
            span: start.merge(self.prev_span()),
        }
    }

    pub(crate) fn parse_type_decl_with_modifiers(&mut self, modifiers: Modifiers) -> TypeDecl {
        self.nested(|p| p.parse_type_decl_inner(modifiers))
            .unwrap_or_else(|| TypeDecl::Error(self.current_span()))
    }

    fn parse_type_decl_inner(&mut self, modifiers: Modifiers) -> TypeDecl {
        match self.current() {
            TokenKind::KwClass => TypeDecl::Class(self.parse_class_decl(modifiers)),
            TokenKind::KwInterface => TypeDecl::Interface(self.parse_interface_decl(modifiers)),
            TokenKind::KwEnum => TypeDecl::Enum(self.parse_enum_decl(modifiers)),
            TokenKind::At if self.peek_kind(1) == TokenKind::KwInterface => {
                TypeDecl::Annotation(self.parse_annotation_type_decl(modifiers))
            }
            TokenKind::Ident if self.is_contextual("record") => {
                TypeDecl::Record(self.parse_record_decl(modifiers))
            }
            _ => {
                let span = self.current_span();
                self.error_here_with_help(
                    "class, interface, enum, or record expected",
                    "declare a `class`, `interface`, `enum`, or `record`",
                );
                TypeDecl::Error(span)
            }
        }
    }

    fn parse_class_decl(&mut self, modifiers: Modifiers) -> ClassDecl {
        let start = if modifiers.span.range.is_empty() {
            self.current_span()
        } else {
            modifiers.span
        };
        let _ = self.expect(TokenKind::KwClass);
        let name = self.parse_type_ident();
        let type_params = self.parse_type_parameters();
        let extends = self
            .eat(TokenKind::KwExtends)
            .then(|| self.parse_class_or_interface_type());
        let implements = if self.eat(TokenKind::KwImplements) {
            self.parse_type_list()
        } else {
            Vec::new()
        };
        let permits = self.parse_permits_clause();
        let members = self.parse_class_body(Some(&name.name), BodyKind::Class);
        let span = start.merge(self.prev_span());
        ClassDecl {
            modifiers,
            name,
            type_params,
            extends,
            implements,
            permits,
            members,
            span,
        }
    }

    fn parse_interface_decl(&mut self, modifiers: Modifiers) -> InterfaceDecl {
        let start = if modifiers.span.range.is_empty() {
            self.current_span()
        } else {
            modifiers.span
        };
        let _ = self.expect(TokenKind::KwInterface);
        let name = self.parse_type_ident();
        let type_params = self.parse_type_parameters();
        let extends = if self.eat(TokenKind::KwExtends) {
            self.parse_type_list()
        } else {
            Vec::new()
        };
        let permits = self.parse_permits_clause();
        let members = self.parse_class_body(None, BodyKind::Class);
        let span = start.merge(self.prev_span());
        InterfaceDecl {
            modifiers,
            name,
            type_params,
            extends,
            permits,
            members,
            span,
        }
    }

    fn parse_enum_decl(&mut self, modifiers: Modifiers) -> EnumDecl {
        let start = if modifiers.span.range.is_empty() {
            self.current_span()
        } else {
            modifiers.span
        };
        let _ = self.expect(TokenKind::KwEnum);
        let name = self.parse_type_ident();
        let implements = if self.eat(TokenKind::KwImplements) {
            self.parse_type_list()
        } else {
            Vec::new()
        };
        self.recover_class_body_open();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return EnumDecl {
                modifiers,
                name,
                implements,
                constants: Vec::new(),
                members: Vec::new(),
                span: start.merge(self.prev_span()),
            };
        }
        let mut constants = Vec::new();
        while !self.at(TokenKind::Semi) && !self.at(TokenKind::RBrace) && !self.at_eof() {
            let c_start = self.current_span();
            let annotations = self.parse_annotations();
            if self.at(TokenKind::Semi) || self.at(TokenKind::RBrace) {
                break;
            }
            let c_name = self.parse_ident();
            let args = if self.at(TokenKind::LParen) {
                let list = self.parse_call_arguments();
                self.arena.expr_list(list).to_vec()
            } else {
                Vec::new()
            };
            let body = self
                .at(TokenKind::LBrace)
                .then(|| self.parse_class_body(None, BodyKind::Class));
            constants.push(EnumConstant {
                annotations,
                name: c_name,
                args,
                body,
                span: c_start.merge(self.prev_span()),
            });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let mut members = Vec::new();
        if self.eat(TokenKind::Semi) {
            while !self.at(TokenKind::RBrace) && !self.at_eof() {
                let pos_before = self.pos;
                let member =
                    self.parse_member_decl(Some(&name.name), BodyKind::Class, &mut members);
                members.push(member);
                if self.pos == pos_before {
                    let s = self.current_span();
                    self.error_here_with_help(
                        "class member expected",
                        "declare a field, method, constructor, initializer block, or nested type",
                    );
                    self.sync_to_next_member();
                    members.push(MemberDecl::Error(s));
                }
            }
        }
        let _ = self.expect_closing(TokenKind::RBrace, open_span);
        EnumDecl {
            modifiers,
            name,
            implements,
            constants,
            members,
            span: start.merge(self.prev_span()),
        }
    }

    fn parse_annotation_type_decl(&mut self, modifiers: Modifiers) -> AnnotationTypeDecl {
        let start = if modifiers.span.range.is_empty() {
            self.current_span()
        } else {
            modifiers.span
        };
        let _ = self.expect(TokenKind::At);
        let _ = self.expect(TokenKind::KwInterface);
        if !self.version.supports_generics() {
            self.version_error(start, "annotations", "5");
        }
        let name = self.parse_type_ident();
        let members = self.parse_class_body(None, BodyKind::Annotation);
        AnnotationTypeDecl {
            modifiers,
            name,
            members,
            span: start.merge(self.prev_span()),
        }
    }

    fn parse_record_decl(&mut self, modifiers: Modifiers) -> RecordDecl {
        let start = if modifiers.span.range.is_empty() {
            self.current_span()
        } else {
            modifiers.span
        };
        let _ = self.bump(); // `record`
        if !self.version.supports_records() {
            self.version_error(start, "records", "16");
        }
        let name = self.parse_type_ident();
        let type_params = self.parse_type_parameters();
        let open_paren = self.current_span();
        let mut components = Vec::new();
        if self.expect(TokenKind::LParen) {
            if !self.at(TokenKind::RParen) {
                loop {
                    if self.at_eof() || self.at(TokenKind::RParen) {
                        self.error_here_with_help(
                            "record component expected",
                            "provide a component after the comma",
                        );
                        break;
                    }
                    let c_start = self.current_span();
                    let mut annotations = self.parse_annotations();
                    let ty = self.parse_reference_type();
                    let ellipsis_annotations = self.parse_annotations();
                    let is_varargs = self.eat(TokenKind::Ellipsis);
                    if !ellipsis_annotations.is_empty() && !is_varargs {
                        self.error_here_with_help(
                            "'...' expected",
                            "place the annotation before the component type",
                        );
                    }
                    annotations.extend(ellipsis_annotations);
                    let c_name = self.parse_ident();
                    let (extra, annotated) = self.declarator_dims(&ty, is_varargs);
                    self.check_varargs(is_varargs, extra);
                    let ty = annotated.unwrap_or_else(|| {
                        ty.wrap_array_dims(extra, c_start.merge(self.prev_span()))
                    });
                    components.push(RecordComponent {
                        annotations,
                        ty,
                        is_varargs,
                        name: c_name,
                        span: c_start.merge(self.prev_span()),
                    });
                    if self.eat(TokenKind::Comma) {
                        continue;
                    }
                    if self.at(TokenKind::RParen) || self.at_eof() {
                        break;
                    }
                    self.error_here_with_help(
                        "',' or ')' expected",
                        "separate record components with `,` or close the component list with `)`",
                    );
                    while !matches!(
                        self.current(),
                        TokenKind::Comma
                            | TokenKind::RParen
                            | TokenKind::LBrace
                            | TokenKind::RBrace
                            | TokenKind::Semi
                            | TokenKind::Eof
                    ) {
                        let _ = self.bump();
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
            }
            let _ = self.expect_closing(TokenKind::RParen, open_paren);
        }
        let implements = if self.eat(TokenKind::KwImplements) {
            self.parse_type_list()
        } else {
            Vec::new()
        };
        let members = self.parse_class_body(Some(&name.name), BodyKind::Record);
        RecordDecl {
            modifiers,
            name,
            type_params,
            components,
            implements,
            members,
            span: start.merge(self.prev_span()),
        }
    }

    fn parse_permits_clause(&mut self) -> Vec<TypeRef> {
        if self.is_contextual("permits") {
            let p_span = self.current_span();
            let _ = self.bump();
            if !self.version.supports_sealed_classes() {
                self.version_error(p_span, "sealed classes", "17");
            }
            self.parse_type_list()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn parse_type_list(&mut self) -> Vec<TypeRef> {
        let mut types = vec![self.parse_class_or_interface_type()];
        while self.eat(TokenKind::Comma) {
            types.push(self.parse_class_or_interface_type());
        }
        types
    }

    pub(crate) fn parse_class_body(
        &mut self,
        enclosing_name: Option<&str>,
        body_kind: BodyKind,
    ) -> Vec<MemberDecl> {
        let mut members = Vec::new();
        // Recover from bad tokens in the header (e.g. `extends 123, 456 {}`)
        // without dumping the class body into top-level scope.
        self.recover_class_body_open();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LBrace) {
            return members;
        }
        while !self.at(TokenKind::RBrace) && !self.at_eof() {
            let pos_before = self.pos;
            let member = self.parse_member_decl(enclosing_name, body_kind, &mut members);
            members.push(member);
            if self.pos == pos_before {
                let err_span = self.current_span();
                self.error_here_with_help(
                    "class member expected",
                    "declare a field, method, constructor, initializer block, or nested type",
                );
                self.sync_to_next_member();
                members.push(MemberDecl::Error(err_span));
            }
        }
        let _ = self.expect_closing(TokenKind::RBrace, open_span);
        members
    }

    #[expect(
        clippy::too_many_lines,
        reason = "field/method/constructor disambiguation handles annotations, type parameters, and array dims"
    )]
    pub(crate) fn parse_member_decl(
        &mut self,
        enclosing_name: Option<&str>,
        body_kind: BodyKind,
        members: &mut Vec<MemberDecl>,
    ) -> MemberDecl {
        if self.at(TokenKind::Semi) {
            let span = self.current_span();
            let _ = self.bump();
            return MemberDecl::Empty(span);
        }

        let start = self.current_span();

        // Instance initializer `{ ... }`
        if self.at(TokenKind::LBrace) {
            let block = self.parse_block();
            let span = block.span;
            return MemberDecl::Initializer {
                is_static: false,
                block,
                span,
            };
        }

        let mut modifiers = self.parse_modifiers();

        // Static initializer `static { ... }`
        if modifiers.flags == ModifierFlags::STATIC
            && modifiers.annotations.is_empty()
            && self.at(TokenKind::LBrace)
        {
            let block = self.parse_block();
            let span = start.merge(block.span);
            return MemberDecl::Initializer {
                is_static: true,
                block,
                span,
            };
        }

        // Nested type declaration
        if self.is_type_keyword_here() {
            return MemberDecl::Type(self.parse_type_decl_with_modifiers(modifiers));
        }

        // Optional generic type parameters `<T>` on method or constructor
        let type_params = self.parse_type_parameters();

        // Constructor or compact record constructor: `Name(...)` or `Name { ... }`
        if self.at(TokenKind::Ident)
            && let Some(class_name) = enclosing_name
            && self.current_text() == class_name
        {
            if self.peek_kind(1) == TokenKind::LParen {
                let name = self.parse_ident();
                let (receiver_param, params) = self.parse_formal_params();
                let throws = self.parse_throws_clause();
                let body = self.parse_block();
                let span = start.merge(body.span);
                return MemberDecl::Constructor(ConstructorDecl {
                    modifiers,
                    type_params,
                    name,
                    receiver_param,
                    params,
                    throws,
                    body,
                    span,
                });
            }
            if type_params.is_empty() && self.peek_kind(1) == TokenKind::LBrace {
                let name = self.parse_ident();
                let body = self.parse_block();
                let span = start.merge(body.span);
                if body_kind == BodyKind::Record {
                    return MemberDecl::CompactConstructor(CompactConstructorDecl {
                        modifiers,
                        name,
                        body,
                        span,
                    });
                }
                self.error_at_with_help(
                    name.span,
                    "compact constructors are only allowed in record declarations",
                    "add a parameter list `()` for a regular constructor, or declare a `record`",
                );
                return MemberDecl::Error(span);
            }
        }

        // Detect a method missing a return type or a misspelled constructor (`Fooo(...) { ... }`)
        // before falling through to `parse_reference_type()`, which would misparse `Fooo` as a
        // return type and cascade into unresolved-type + missing-return errors.
        if self.at(TokenKind::Ident)
            && self.peek_kind(1) == TokenKind::LParen
            && let Some(class_name) = enclosing_name
        {
            let bad_name = self.parse_ident();
            let _ = self.parse_formal_params();
            let _ = self.parse_throws_clause();
            if self.at(TokenKind::LBrace) {
                let _ = self.parse_block();
            } else {
                let _ = self.eat(TokenKind::Semi);
            }
            let span = start.merge(self.prev_span());
            let mut diag = crate::diagnostic::Diagnostic::error(
                crate::diagnostic::DiagnosticCode::MISSING_RETURN_TYPE,
                bad_name.span,
                "invalid method declaration; return type required",
            );
            let close_to_ctor = crate::diagnostic::suggest_similar_name(
                bad_name.name.as_str(),
                std::iter::once(class_name),
            )
            .is_some();
            if close_to_ctor {
                diag = diag
                    .with_help(format!(
                        "if you meant to declare a constructor, rename `{}` to `{class_name}`; otherwise add a return type such as `void`",
                        bad_name.name
                    ))
                    .with_suggestion(crate::diagnostic::Suggestion::new(
                        bad_name.span,
                        class_name,
                        format!("rename to constructor `{class_name}`"),
                        crate::diagnostic::Applicability::MaybeIncorrect,
                    ))
                    .with_suggestion(crate::diagnostic::Suggestion::new(
                        crate::span::Span::new(
                            bad_name.span.file,
                            crate::span::TextRange::new(
                                bad_name.span.range.start,
                                bad_name.span.range.start,
                            ),
                        ),
                        "void ",
                        "add `void` return type",
                        crate::diagnostic::Applicability::MaybeIncorrect,
                    ));
            } else {
                diag = diag
                    .with_help("add a return type (such as `void`) before the method name")
                    .with_suggestion(crate::diagnostic::Suggestion::new(
                        crate::span::Span::new(
                            bad_name.span.file,
                            crate::span::TextRange::new(
                                bad_name.span.range.start,
                                bad_name.span.range.start,
                            ),
                        ),
                        "void ",
                        "add `void` return type",
                        crate::diagnostic::Applicability::MaybeIncorrect,
                    ));
            }
            self.diagnostics.push(diag);
            return MemberDecl::Error(span);
        }

        // Annotations after the method type parameters may target the
        // declaration as well as its result, just like leading annotations.
        if !type_params.is_empty() {
            modifiers.annotations.extend(self.parse_annotations());
        }

        // Only a method result can be void.
        let ty = if self.eat(TokenKind::KwVoid) {
            TypeRef::Void(self.prev_span())
        } else {
            self.parse_reference_type()
        };
        let name = self.parse_ident();

        if self.at(TokenKind::LParen) {
            // Method declaration
            let (receiver_param, params) = self.parse_formal_params();
            if modifiers.flags.contains(ModifierFlags::STATIC)
                && let Some(receiver) = &receiver_param
            {
                self.error_at_with_help(
                    receiver.span,
                    "non-static variable this cannot be referenced from a static context",
                    "remove the receiver parameter",
                );
            }
            let (extra_return_dims, annotated) = self.declarator_dims(&ty, false);
            if matches!(ty, TypeRef::Void(_)) && extra_return_dims != 0 {
                self.error_at_with_help(
                    ty.span(),
                    "invalid void array",
                    "remove the array dimensions",
                );
            }
            let throws = self.parse_throws_clause();
            let default_value = (body_kind == BodyKind::Annotation
                && self.eat(TokenKind::KwDefault))
            .then(|| self.parse_annotation_value());
            let body = if self.at(TokenKind::LBrace) {
                Some(self.parse_block())
            } else {
                let _ = self.expect(TokenKind::Semi);
                None
            };
            let span = start.merge(self.prev_span());
            MemberDecl::Method(MethodDecl {
                modifiers,
                type_params,
                extra_return_dims: if annotated.is_some() {
                    0
                } else {
                    extra_return_dims
                },
                return_type: annotated.unwrap_or(ty),
                name,
                receiver_param,
                params,
                throws,
                default_value,
                body,
                span,
            })
        } else {
            if !type_params.is_empty() {
                let tp_span = type_params
                    .first()
                    .map_or(start, |tp| tp.span)
                    .merge(type_params.last().map_or(start, |tp| tp.span));
                self.error_at_with_help(
                    tp_span,
                    "type parameters are not allowed on field declarations",
                    "type parameters are only allowed on methods and constructors",
                );
            }
            if matches!(ty, TypeRef::Void(_)) {
                self.error_at_with_help(
                    ty.span(),
                    "'void' type not allowed here",
                    "declare a field with a value type",
                );
            }
            // A declaration can share its base type, but an annotated
            // suffix belongs to exactly one declarator (JLS 10.2).
            let mut declarators: Vec<VarDeclarator> = Vec::new();
            let mut own_type = None;
            let mut current = name;
            loop {
                let (extra_dims, annotated) = self.declarator_dims(&ty, false);
                if let Some(last) = declarators.last()
                    && (annotated.is_some() || own_type.is_some())
                {
                    members.push(MemberDecl::Field(FieldDecl {
                        modifiers: modifiers.clone(),
                        ty: own_type.take().unwrap_or_else(|| ty.clone()),
                        span: start.merge(last.span),
                        declarators: std::mem::take(&mut declarators),
                    }));
                }
                own_type = annotated;
                let init = self
                    .eat(TokenKind::Eq)
                    .then(|| self.parse_var_initializer());
                declarators.push(VarDeclarator {
                    name: current,
                    extra_dims: if own_type.is_some() { 0 } else { extra_dims },
                    annotated_ty: None,
                    init,
                    span: current.span.merge(self.prev_span()),
                });
                if !self.eat(TokenKind::Comma) {
                    break;
                }
                current = self.parse_ident();
            }
            let _ = self.expect(TokenKind::Semi);
            MemberDecl::Field(FieldDecl {
                modifiers,
                ty: own_type.unwrap_or(ty),
                declarators,
                span: start.merge(self.prev_span()),
            })
        }
    }

    pub(crate) fn parse_formal_params(&mut self) -> (Option<ReceiverParam>, Vec<Param>) {
        let mut receiver = None;
        let mut params = Vec::new();
        let open_span = self.current_span();
        if !self.expect(TokenKind::LParen) {
            return (receiver, params);
        }
        if self.eat(TokenKind::RParen) {
            return (receiver, params);
        }

        let mut first = true;
        loop {
            if self.at_eof() || self.at(TokenKind::RParen) {
                self.error_here_with_help(
                    "parameter expected",
                    "provide a parameter after the comma",
                );
                break;
            }
            let p_start = self.current_span();
            let mut modifiers = self.parse_modifiers();
            let mut ty = self.parse_reference_type();

            // Check for explicit receiver parameter (`Type this` or `Type Outer.this`) on first parameter.
            if first
                && modifiers.flags.is_empty()
                && (self.at(TokenKind::KwThis)
                    || (self.at(TokenKind::Ident)
                        && self.peek_kind(1) == TokenKind::Dot
                        && self.peek_kind(2) == TokenKind::KwThis))
            {
                let qualifier = self.at(TokenKind::Ident).then(|| {
                    let q = self.parse_ident();
                    let _ = self.bump(); // `.`
                    q
                });
                let _ = self.expect(TokenKind::KwThis);
                if !self.version.supports_lambdas() {
                    self.version_error(p_start, "receiver parameters", "8");
                }
                // A receiver has no declaration annotations. Leading annotations
                // apply to the receiver type and must survive parsing.
                if let TypeRef::Named { segments, .. } = &mut ty
                    && let Some(first) = segments.first_mut()
                {
                    first.annotations.append(&mut modifiers.annotations);
                }
                receiver = Some(ReceiverParam {
                    ty,
                    qualifier,
                    span: p_start.merge(self.prev_span()),
                });
            } else {
                let varargs_annotations = self.parse_annotations();
                let is_varargs = self.eat(TokenKind::Ellipsis);
                if !varargs_annotations.is_empty() && !is_varargs {
                    self.error_here_with_help(
                        "'...' expected",
                        "place the annotation before the parameter type",
                    );
                }
                if is_varargs && !self.version.supports_generics() {
                    self.version_error(self.prev_span(), "varargs", "5");
                }
                let name = self.parse_ident();
                let (extra_dims, annotated) = self.declarator_dims(&ty, is_varargs);
                self.check_varargs(is_varargs, extra_dims);
                params.push(Param {
                    modifiers,
                    extra_dims: if annotated.is_some() { 0 } else { extra_dims },
                    ty: annotated.unwrap_or(ty),
                    is_varargs,
                    varargs_annotations,
                    name,
                    span: p_start.merge(self.prev_span()),
                });
            }
            first = false;
            if self.eat(TokenKind::Comma) {
                continue;
            }
            if self.at(TokenKind::RParen) || self.at_eof() {
                break;
            }
            // Panic-mode recovery: neither `,` nor `)` followed the parameter (e.g., `void f(int a b) {}`).
            self.error_here_with_help(
                "',' or ')' expected",
                "separate parameters with `,` or close the parameter list with `)`",
            );
            while !matches!(
                self.current(),
                TokenKind::Comma
                    | TokenKind::RParen
                    | TokenKind::LBrace
                    | TokenKind::RBrace
                    | TokenKind::Semi
                    | TokenKind::Eof
            ) {
                let _ = self.bump();
            }
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let _ = self.expect_closing(TokenKind::RParen, open_span);
        (receiver, params)
    }

    pub(crate) fn check_varargs(&mut self, is_varargs: bool, extra_dims: u8) {
        if is_varargs && extra_dims != 0 {
            self.error_here_with_help(
                "legacy array notation not allowed on variable-arity parameter",
                "move array dimensions before the ellipsis",
            );
        }
        if is_varargs && self.at(TokenKind::Comma) {
            self.error_here_with_help(
                "variable-arity parameter must be last",
                "move the variable-arity parameter to the end",
            );
        }
    }

    pub(crate) fn parse_throws_clause(&mut self) -> Vec<TypeRef> {
        if self.eat(TokenKind::KwThrows) {
            self.parse_type_list()
        } else {
            Vec::new()
        }
    }
}
