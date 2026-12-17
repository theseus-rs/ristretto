//! Type reference, type parameter, and type argument parsing.

use crate::ast::{PrimitiveKind, TypeParam, TypeRef, TypeSegment, WildcardBound};
use crate::lexer::TokenKind;
use crate::parser::Parser;

type ArrayDimension = (Vec<crate::ast::Annotation>, crate::Span);

impl Parser<'_> {
    pub(crate) fn parse_type_ident(&mut self) -> crate::ast::Ident {
        let ident = self.parse_ident();
        if self.restricted_type_name(&ident.name) {
            self.error_at_with_help(
                ident.span,
                format!("'{}' is not allowed here", ident.name),
                "choose a different type name",
            );
        }
        ident
    }

    fn restricted_type_name(&self, name: &str) -> bool {
        match name {
            "var" => self.version.supports_var(),
            "yield" => self.version.supports_switch_expressions(),
            "record" => self.version.supports_records(),
            "sealed" | "permits" => self.version.supports_sealed_classes(),
            _ => false,
        }
    }

    /// Only local declarations, lambda parameters and record subpatterns allow inference.
    pub(crate) fn parse_inferable_type(&mut self) -> TypeRef {
        if self.version.supports_var()
            && self.is_contextual("var")
            && matches!(
                self.peek_kind(1),
                TokenKind::Ident | TokenKind::KwUnderscore
            )
        {
            let _ = self.bump();
            return TypeRef::Var(self.prev_span());
        }
        self.parse_reference_type()
    }

    /// Parse a reference type (no `void` or `var`).
    pub(crate) fn parse_reference_type(&mut self) -> TypeRef {
        let start = self.current_span();
        let annotations = self.parse_annotations();
        if let Some(prim) = self.eat_primitive_kind() {
            let ty = TypeRef::Primitive {
                annotations,
                kind: prim,
                span: start.merge(self.prev_span()),
            };
            return self.parse_array_dims(ty);
        }
        let base = self.parse_named_type_with_annotations(annotations, false);
        self.parse_array_dims(base)
    }

    /// Parse a class or interface type (no trailing array brackets).
    pub(crate) fn parse_class_or_interface_type(&mut self) -> TypeRef {
        let annotations = self.parse_annotations();
        self.parse_named_type_with_annotations(annotations, false)
    }

    pub(crate) fn parse_named_type_with_annotations(
        &mut self,
        first_annotations: Vec<crate::ast::Annotation>,
        creation: bool,
    ) -> TypeRef {
        let start = first_annotations
            .first()
            .map_or_else(|| self.current_span(), |a| a.span);
        if !self.at(TokenKind::Ident) {
            let span = self.current_span();
            self.error_here_with_help(
                "type expected",
                "provide a primitive type, class/interface name, or array type",
            );
            return TypeRef::Error(span);
        }
        let name = self.parse_ident();
        let type_args = self
            .at(TokenKind::Lt)
            .then(|| self.parse_type_arguments_inner(creation));
        let mut segments = vec![TypeSegment {
            annotations: first_annotations,
            name,
            type_args,
        }];

        while self.at(TokenKind::Dot) {
            // Stop before `.class`, `.this`, `.super`, `.new`, or `.*`
            let next = self.peek_kind(1);
            if matches!(
                next,
                TokenKind::KwClass
                    | TokenKind::KwThis
                    | TokenKind::KwSuper
                    | TokenKind::KwNew
                    | TokenKind::Star
            ) {
                break;
            }
            if next != TokenKind::Ident && next != TokenKind::At {
                break;
            }
            let _ = self.bump(); // `.`
            let seg_anns = self.parse_annotations();
            let seg_name = self.parse_ident();
            let seg_args = self
                .at(TokenKind::Lt)
                .then(|| self.parse_type_arguments_inner(creation));
            segments.push(TypeSegment {
                annotations: seg_anns,
                name: seg_name,
                type_args: seg_args,
            });
        }

        if let Some(last) = segments.last()
            && self.restricted_type_name(&last.name.name)
        {
            self.error_at_with_help(
                last.name.span,
                format!("'{}' is not allowed here", last.name.name),
                "use an explicit type name",
            );
        }
        let span = start.merge(self.prev_span());
        TypeRef::Named { segments, span }
    }

    // Each successive bracket pair in source denotes a deeper component
    // (JLS 10.2). Construct the array nodes from the inside out.
    pub(crate) fn parse_array_dims(&mut self, ty: TypeRef) -> TypeRef {
        let dims = self.parse_dimensions(0);
        Self::wrap_dimensions(ty, dims)
    }

    pub(crate) fn wrap_dimensions(mut ty: TypeRef, dims: Vec<ArrayDimension>) -> TypeRef {
        for (annotations, end) in dims.into_iter().rev() {
            let span = ty.span().merge(end);
            ty = TypeRef::Array {
                element: Box::new(ty),
                annotations,
                span,
            };
        }
        ty
    }

    pub(crate) fn check_array_rank(&mut self, rank: usize) {
        if rank == 256 {
            self.error_at_with_help(
                self.prev_span(),
                "array type has too many dimensions",
                "use at most 255 array dimensions",
            );
        }
    }

    fn parse_dimensions(&mut self, rank: usize) -> Vec<ArrayDimension> {
        let mut dims = Vec::new();
        let mut count = rank;
        while self.at(TokenKind::LBracket) || self.at(TokenKind::At) {
            let cp = self.checkpoint();
            let annotations = self.parse_annotations();
            if !self.eat(TokenKind::LBracket) || !self.eat(TokenKind::RBracket) {
                self.restore(cp);
                break;
            }
            count += 1;
            self.check_array_rank(count);
            if count <= 255 {
                dims.push((annotations, self.prev_span()));
            }
        }
        dims
    }

    pub(super) fn parse_declarator_dimensions(
        &mut self,
        ty: &TypeRef,
        varargs: bool,
    ) -> Vec<ArrayDimension> {
        if !varargs && !matches!(self.current(), TokenKind::LBracket | TokenKind::At) {
            return Vec::new();
        }
        let mut base = ty;
        let mut rank = usize::from(varargs);
        while let TypeRef::Array { element, .. } = base {
            base = element;
            rank += 1;
        }
        self.check_array_rank(rank);
        self.parse_dimensions(rank)
    }

    // Keep the compact legacy count for unannotated suffixes. Annotated
    // dimensions need their own type nodes to preserve each type path.
    pub(crate) fn declarator_dims(&mut self, ty: &TypeRef, varargs: bool) -> (u8, Option<TypeRef>) {
        let dims = self.parse_declarator_dimensions(ty, varargs);
        let count = u8::try_from(dims.len()).unwrap_or(u8::MAX);
        if dims.iter().any(|(anns, _)| !anns.is_empty()) {
            (count, Some(Self::wrap_dimensions(ty.clone(), dims)))
        } else {
            (count, None)
        }
    }

    pub(crate) fn parse_extra_array_dims(&mut self) -> u8 {
        u8::try_from(self.parse_dimensions(0).len()).unwrap_or(u8::MAX)
    }

    pub(crate) fn eat_primitive_kind(&mut self) -> Option<PrimitiveKind> {
        let kind = match self.current() {
            TokenKind::KwBoolean => PrimitiveKind::Boolean,
            TokenKind::KwByte => PrimitiveKind::Byte,
            TokenKind::KwShort => PrimitiveKind::Short,
            TokenKind::KwInt => PrimitiveKind::Int,
            TokenKind::KwLong => PrimitiveKind::Long,
            TokenKind::KwChar => PrimitiveKind::Char,
            TokenKind::KwFloat => PrimitiveKind::Float,
            TokenKind::KwDouble => PrimitiveKind::Double,
            _ => return None,
        };
        let _ = self.bump();
        Some(kind)
    }

    /// Parse a nonempty list of explicit type arguments.
    pub(crate) fn parse_type_arguments(&mut self) -> Vec<TypeRef> {
        // Explicit invocation arguments must be proper types. Nested type
        // arguments (e.g. m.<List<?>>f()) follow the ordinary type grammar.
        let args = self.parse_type_arguments_inner(false);
        self.reject_direct_wildcards(&args);
        args
    }

    pub(super) fn reject_direct_wildcards(&mut self, args: &[TypeRef]) {
        for arg in args {
            if let TypeRef::Wildcard { span, .. } = arg {
                self.error_at_with_help(
                    *span,
                    "wildcard not allowed here",
                    "supply a concrete type argument or use type inference",
                );
            }
        }
    }

    fn parse_type_arguments_inner(&mut self, creation: bool) -> Vec<TypeRef> {
        let start = self.current_span();
        let _ = self.expect(TokenKind::Lt);
        if !self.version.supports_generics() {
            self.version_error(start, "generics", "5");
        }
        let mut args = Vec::new();
        if self.eat_type_gt() {
            if !creation || !self.at(TokenKind::LParen) {
                self.error_at_with_help(
                    start,
                    "type argument expected",
                    "use <> only when creating a class instance",
                );
            }
            if !self.version.supports_java7_features() {
                self.version_error(start, "diamond operator", "7");
            }
            return args;
        }
        loop {
            if self.at_eof() {
                break;
            }
            let Some(arg) = self.nested(Self::parse_type_argument) else {
                break;
            };
            args.push(arg);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let _ = self.expect_type_gt();
        args
    }

    pub(crate) fn parse_type_argument(&mut self) -> TypeRef {
        let start = self.current_span();
        let annotations = self.parse_annotations();
        if self.eat(TokenKind::Question) {
            let bound = if self.eat(TokenKind::KwExtends) {
                Some(WildcardBound::Extends(Box::new(
                    self.parse_reference_type(),
                )))
            } else if self.eat(TokenKind::KwSuper) {
                Some(WildcardBound::Super(Box::new(self.parse_reference_type())))
            } else {
                None
            };
            return TypeRef::Wildcard {
                annotations,
                bound,
                span: start.merge(self.prev_span()),
            };
        }
        if let Some(prim) = self.eat_primitive_kind() {
            let ty = TypeRef::Primitive {
                annotations,
                kind: prim,
                span: start.merge(self.prev_span()),
            };
            return self.parse_array_dims(ty);
        }
        let base = self.parse_named_type_with_annotations(annotations, false);
        self.parse_array_dims(base)
    }

    /// Parse `<T extends A & B, U>` type parameter list.
    pub(crate) fn parse_type_parameters(&mut self) -> Vec<TypeParam> {
        if !self.at(TokenKind::Lt) {
            return Vec::new();
        }
        let start = self.current_span();
        let _ = self.bump();
        if !self.version.supports_generics() {
            self.version_error(start, "generics", "5");
        }
        let mut params = Vec::new();
        while !self.at_eof() {
            let p_start = self.current_span();
            let annotations = self.parse_annotations();
            let name = self.parse_type_ident();
            let mut bounds = Vec::new();
            if self.eat(TokenKind::KwExtends) {
                let first = self.parse_reference_type();
                if matches!(first, TypeRef::Primitive { .. } | TypeRef::Array { .. }) {
                    self.error_at_with_help(
                        first.span(),
                        "unexpected type in type parameter bound",
                        "use a class, interface or type variable as the first bound",
                    );
                }
                bounds.push(first);
                while self.eat(TokenKind::Amp) {
                    bounds.push(self.parse_reference_type());
                }
            }
            params.push(TypeParam {
                annotations,
                name,
                bounds,
                span: p_start.merge(self.prev_span()),
            });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let _ = self.expect_type_gt();
        params
    }
}
