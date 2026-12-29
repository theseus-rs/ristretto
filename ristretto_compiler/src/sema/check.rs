//! Phase 4 of semantic analysis: parallel expression/statement type checking, JLS §15.12 overload
//! resolution, generic inference, lambdas, method references, patterns, and switch typing.

/// Matched overload candidate tuple: `(candidate, instantiated_params, return_type, expected_for_poly)`.
type MatchedCandidate<'a> = (&'a CandidateMethod, Vec<Type>, Type, Option<Type>);

use crate::ast::{
    AssignOp, AstArena, BinaryOp, Block, CompilationUnit, CompilationUnitKind, Expr, ExprId,
    ExprKind, ForInit, InstanceOfCheck, LambdaBody, LambdaParams, Literal, LocalVarDecl,
    MemberDecl, MethodRefReceiver, ModifierFlags, Pattern, PrimitiveKind, Stmt, StmtId,
    SwitchArmBody, SwitchBlock, SwitchLabel, TryResource, TypeDecl, TypeRef, UnaryOp,
};
use crate::diagnostic::{
    Applicability, Diagnostic, DiagnosticBag, DiagnosticCode, Label, Suggestion,
    boxed_wrapper_suggestion, parse_string_hint, suggest_similar_name,
};
use crate::intern::Symbol;
use crate::sema::const_eval::{
    ConstValue, eval_const_binary, eval_const_binary_owned, eval_const_unary,
    parse_float_or_double, parse_int_literal, parse_long_literal,
};
use crate::sema::enter::{
    TypeUseSink, compact_class_name, find_nested_type_in_hierarchy, infer_inner_class_owner,
    resolve_type_ref_recording,
};
use crate::sema::env::{
    CandidateMethod, ClassKind, ClassSymbol, METHOD_TYPE_VAR_TAG, MethodRefKind, MethodRefTarget,
    MethodResolution, Resolution, SymbolTable, UnitSema, default_class_type,
    default_class_type_with_owner, make_type_var_map,
};
use crate::span::{FileId, SourceFile, Span, TextRange};
use crate::types::hierarchy::{
    binary_numeric_promotion, capture_conversion, is_assignable, is_castable,
    is_constant_narrowing_assignable, is_erased_subtype, is_subtype, is_subtype_unchecked, lub,
    project_supertype, unary_numeric_promotion, upward_project_captures,
};
use crate::types::inference::InferenceContext;
use crate::types::{ClassType, Type, TypeArg, method_descriptor};
use crate::version::SourceVersion;
use ahash::{AHashMap, AHashSet};
use std::fmt::Write;
use std::sync::Arc;

/// Type-check all bodies in a single [`CompilationUnit`] against a read-only [`SymbolTable`].
#[must_use]
pub fn check_unit(
    unit: &CompilationUnit,
    file: &SourceFile,
    table: &SymbolTable,
    version: SourceVersion,
) -> (UnitSema, DiagnosticBag) {
    let default_lint = crate::options::LintOptions::default();
    check_unit_with_lint(unit, file, table, version, &default_lint, false)
}

/// Type-check all bodies in a single [`CompilationUnit`] with explicit lint settings.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Initializes BodyChecker, dispatches unit kinds, and finalizes anonymous diamond hierarchy checks"
)]
pub fn check_unit_with_lint(
    unit: &CompilationUnit,
    file: &SourceFile,
    table: &SymbolTable,
    version: SourceVersion,
    lint: &crate::options::LintOptions,
    deprecation: bool,
) -> (UnitSema, DiagnosticBag) {
    let mut diagnostics = DiagnosticBag::new();
    let sema = UnitSema::new(unit.file_id, unit.expr_count);
    let lint_enabled = lint.any_enabled() || deprecation;
    let mut checker = BodyChecker {
        file_id: unit.file_id,
        source: file.text.as_str(),
        arena: &unit.arena,
        table,
        version,
        lint,
        deprecation,
        lint_enabled,
        suppressed_warnings: Vec::new(),
        in_deprecated_decl: false,
        sema,
        diagnostics: &mut diagnostics,
        current_class: String::new(),
        in_static_context: false,
        ctor_call: None,
        early: false,
        early_enclosing: Vec::new(),
        early_target: None,
        field_initializer: None,
        initializing_static: None,
        initializing_vars: Vec::new(),
        cast_target: None,
        invocation_switch: None,
        return_type: Type::Void,
        tv_scope: AHashMap::new(),
        locals: Vec::new(),
        scope_marks: Vec::new(),
        enclosing_locals: Vec::new(),
        local_types: Vec::new(),
        local_type_marks: Vec::new(),
        anon_counters: AHashMap::new(),
        switch_contexts: Vec::new(),
        switch_results: AHashMap::new(),
        control_frames: Vec::new(),
        break_targets: AHashSet::new(),
        continue_targets: AHashSet::new(),
        anon_diamond_supers: AHashMap::new(),
        poly_inferred_exprs: AHashSet::new(),
        unconstrained_call: None,
        lambda_ret_override: None,
        member_context: MemberContext::Other,
        last_call_throws: Vec::new(),
        stmt_expr_id: None,
        static_call_recv: false,
        suppress_suggestions: 0,
    };

    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());

    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            if let Some(pkg_decl) = &unit.package
                && !pkg_decl.annotations.is_empty()
            {
                checker.check_annotations_for_target(&pkg_decl.annotations, "PACKAGE");
            }
            for decl in types {
                checker.check_type_decl(decl, &pkg, None);
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let cname = compact_class_name(file);
            checker.check_class_members(&cname, members);
        }
        CompilationUnitKind::Modular(mdecl) => {
            checker.check_annotations_for_target(&mdecl.annotations, "MODULE");
            checker.check_module_decl(mdecl);
        }
    }

    // Check once against final inference results, after speculative overload checks.
    // Sort deterministically by source span/id so diagnostic ordering never depends on hash order.
    let mut anon_entries: Vec<(ExprId, String)> = checker
        .sema
        .anonymous_classes
        .iter()
        .map(|(&id, name)| (id, name.clone()))
        .collect();
    anon_entries.sort_by_key(|(id, _)| (unit.arena.expr_span(*id).range.start, *id));
    for (id, name) in anon_entries {
        if let Some(cls) = table.get_source_class(&name)
            && (cls.is_diamond_anon || checker.sema.anon_super_overrides.contains_key(&name))
            && let Type::Intersection(types) = checker.sema.get_type(id)
            && let Some(inferred) = types.first()
        {
            let mut specialized = cls.as_ref().clone();
            specialized.set_diamond_super(inferred.clone());
            if cls.super_class.as_ref().is_some_and(Type::is_error) {
                super::hierarchy_check::check_supertypes(&specialized, table, checker.diagnostics);
                super::hierarchy_check::check_sealed_rules(
                    &specialized,
                    table,
                    checker.diagnostics,
                );
            }
            let bridges = super::hierarchy_check::check_overrides_and_abstracts(
                &specialized,
                table,
                checker.diagnostics,
            );
            checker
                .sema
                .inferred_diamonds
                .insert(cls.internal_name, (inferred.clone(), bridges));
        }
    }
    (checker.sema, diagnostics)
}

enum PermittedSubtype {
    Missing,
    Disjoint,
    Instantiated(Type),
}

type MRefFound<'c> = (
    &'c CandidateMethod,
    MethodRefKind,
    Type,
    Vec<Type>,
    Vec<Type>,
    bool,
);

enum MRefSearch<'c> {
    None,
    Found(MRefFound<'c>),
    Ambiguous(&'c CandidateMethod, &'c CandidateMethod),
}

#[derive(Clone, Debug)]
struct LocalBinding {
    name: Symbol,
    // Class whose declaration crosses the local's lexical scope.
    capturing_class: Symbol,
    ty: Type,
    is_final: bool,
    is_blank_final: bool,
    const_val: Option<ConstValue>,
    decl_span: Span,
}

#[derive(Clone, Debug)]
struct SwitchContext {
    expected: Option<Type>,
    yield_types: Vec<(ExprId, Type)>,
    invocation_phase: Option<u8>,
}

#[derive(Clone, Copy, Debug)]
enum ControlFrame {
    Loop {
        span: Span,
    },
    SwitchStmt {
        span: Span,
    },
    Label {
        name: Symbol,
        is_loop: bool,
        span: Span,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum MemberContext {
    #[default]
    Other,
    Method,
    Constructor,
    InstanceInit,
    StaticInit,
    FieldInit {
        is_static: bool,
    },
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Tracks orthogonal per-unit type-checking context flags"
)]
struct BodyChecker<'a> {
    file_id: FileId,
    source: &'a str,
    arena: &'a AstArena,
    table: &'a SymbolTable,
    version: SourceVersion,
    lint: &'a crate::options::LintOptions,
    deprecation: bool,
    lint_enabled: bool,
    suppressed_warnings: Vec<AHashSet<String>>,
    in_deprecated_decl: bool,
    sema: UnitSema,
    diagnostics: &'a mut DiagnosticBag,
    current_class: String,
    in_static_context: bool,
    ctor_call: Option<Span>,
    early: bool,
    // Enclosing instances still under construction when a nested class was declared.
    early_enclosing: Vec<Symbol>,
    early_target: Option<ExprId>,
    field_initializer: Option<Span>,
    initializing_static: Option<bool>,
    /// Declaration spans of `var` local/resource variables currently evaluating their initializer
    /// (JLS §14.4.1 forbids referencing a `var` variable inside its own initializer).
    initializing_vars: Vec<Span>,
    // The last flag records whether a signature-polymorphic call used this cast.
    cast_target: Option<(ExprId, Type, bool)>,
    invocation_switch: Option<u8>,
    return_type: Type,
    tv_scope: AHashMap<Symbol, Type>,
    locals: Vec<LocalBinding>,
    scope_marks: Vec<usize>,
    enclosing_locals: Vec<LocalBinding>,
    local_types: Vec<(Symbol, Symbol)>,
    local_type_marks: Vec<usize>,
    anon_counters: AHashMap<String, u32>,
    switch_contexts: Vec<SwitchContext>,
    // Result expressions, before conversion to a poly switch's target, for
    // invocation inference and conditional expression classification.
    switch_results: AHashMap<Span, Vec<(ExprId, Type)>>,
    control_frames: Vec<ControlFrame>,
    break_targets: AHashSet<Span>,
    continue_targets: AHashSet<Span>,
    anon_diamond_supers: AHashMap<String, Type>,
    poly_inferred_exprs: AHashSet<ExprId>,
    unconstrained_call: Option<Span>,
    lambda_ret_override: Option<Type>,
    member_context: MemberContext,
    last_call_throws: Vec<Type>,
    /// Expression ID of the active top-level `Stmt::Expr` (used to avoid suggesting invalid
    /// statement-position quick fixes such as removing `()` from `x();`).
    stmt_expr_id: Option<ExprId>,
    /// True while resolving a method call on a type receiver (`ClassName.foo(...)`).
    static_call_recv: bool,
    /// Nesting depth of speculative checks whose diagnostics will be unconditionally discarded;
    /// skips expensive auto-import/classpath/typo suggestion searches while > 0.
    suppress_suggestions: u32,
}

struct MethodRefSignature {
    param_pairs: Vec<(Type, Type)>,
    exact_result: Option<Type>,
}

pub(crate) fn visit_condition_patterns(
    arena: &AstArena,
    expr_id: ExprId,
    when_true: bool,
    visit: &mut impl FnMut(ExprId, &Pattern),
) {
    match &arena.expr(expr_id).kind {
        ExprKind::Paren(inner) => {
            visit_condition_patterns(arena, *inner, when_true, visit);
        }
        ExprKind::Unary {
            op: UnaryOp::LogNot,
            expr: inner,
        } => visit_condition_patterns(arena, *inner, !when_true, visit),
        ExprKind::InstanceOf(io) if when_true => {
            if let InstanceOfCheck::Pattern(pat) = &io.check {
                visit(io.expr, pat);
            }
        }
        ExprKind::Binary { op, left, right }
            if matches!(
                (op, when_true),
                (BinaryOp::LogAnd, true) | (BinaryOp::LogOr, false)
            ) =>
        {
            visit_condition_patterns(arena, *left, when_true, visit);
            visit_condition_patterns(arena, *right, when_true, visit);
        }
        _ => {}
    }
}

impl BodyChecker<'_> {
    fn is_lint_active(&self, category: &str) -> bool {
        if !self.lint_enabled {
            return false;
        }
        let enabled =
            self.lint.is_enabled(category) || (category == "deprecation" && self.deprecation);
        if !enabled {
            return false;
        }
        !self
            .suppressed_warnings
            .iter()
            .any(|set| set.contains(category) || set.contains("all"))
    }

    fn emit_lint_warning(&mut self, category: &'static str, span: Span, msg: impl Into<String>) {
        if self.is_lint_active(category) {
            let mut diag = Diagnostic::warning(Some(category), span, msg);
            let help = match category {
                "unchecked" => Some(
                    "add explicit type arguments or validate the runtime type (or annotate with `@SuppressWarnings(\"unchecked\")` if the cast is guaranteed safe)",
                ),
                "rawtypes" => Some(
                    "specify type arguments (e.g., `List<String>` or `List<?>`) instead of using a raw type",
                ),
                "deprecation" => Some(
                    "replace with the recommended alternative API, or annotate with `@SuppressWarnings(\"deprecation\")`",
                ),
                "cast" => Some("remove the redundant cast"),
                "divzero" => Some(
                    "integer division or remainder by zero always throws `ArithmeticException` at runtime",
                ),
                "serial" => Some(
                    "declare `private static final long serialVersionUID = 1L;` or annotate with `@SuppressWarnings(\"serial\")`",
                ),
                _ => None,
            };
            if let Some(h) = help {
                diag = diag.with_help(h);
            }
            self.diagnostics.push(diag);
        }
    }

    fn push_decl_annotations(&mut self, anns: &[crate::ast::Annotation]) -> (bool, bool) {
        if !self.lint_enabled || anns.is_empty() {
            return (false, self.in_deprecated_decl);
        }
        let prev_depr = self.in_deprecated_decl;
        let mut suppressed: AHashSet<String> = AHashSet::new();
        for ann in anns {
            let last = ann.name.parts.last().map(|p| p.name.as_str());
            if last == Some("Deprecated") {
                self.in_deprecated_decl = true;
            } else if last == Some("SuppressWarnings") {
                for arg in &ann.args {
                    self.collect_suppress_strings(&arg.value, &mut suppressed);
                }
            }
        }
        let pushed = if suppressed.is_empty() {
            false
        } else {
            self.suppressed_warnings.push(suppressed);
            true
        };
        (pushed, prev_depr)
    }

    fn pop_decl_annotations(&mut self, state: (bool, bool)) {
        if state.0 {
            let _ = self.suppressed_warnings.pop();
        }
        self.in_deprecated_decl = state.1;
    }

    fn collect_suppress_strings(
        &self,
        val: &crate::ast::AnnotationValue,
        out: &mut AHashSet<String>,
    ) {
        match val {
            crate::ast::AnnotationValue::Expr(e) => {
                if let ExprKind::Literal(Literal::String(id)) = self.arena.expr(*e).kind {
                    out.insert(String::from_utf16_lossy(self.arena.string(id)));
                }
            }
            crate::ast::AnnotationValue::Array(items, _) => {
                for item in items {
                    self.collect_suppress_strings(item, out);
                }
            }
            crate::ast::AnnotationValue::Annotation(_) => {}
        }
    }

    fn push_scope(&mut self) {
        self.scope_marks.push(self.locals.len());
        self.local_type_marks.push(self.local_types.len());
    }

    fn pop_scope(&mut self) {
        if let Some(mark) = self.scope_marks.pop() {
            self.locals.truncate(mark);
        }
        if let Some(mark) = self.local_type_marks.pop() {
            self.local_types.truncate(mark);
        }
    }

    fn declare_local(
        &mut self,
        name: &str,
        ty: Type,
        is_final: bool,
        const_val: Option<ConstValue>,
        span: Span,
    ) {
        self.declare_local_ex(name, ty, is_final, false, const_val, span);
    }

    fn declare_local_ex(
        &mut self,
        name: &str,
        ty: Type,
        is_final: bool,
        is_blank_final: bool,
        const_val: Option<ConstValue>,
        span: Span,
    ) {
        // Unnamed `_` variables in Java 22+ and parser error sentinels may not emit duplicate diagnostics.
        if (name == "_" && self.version.supports_unnamed_variables()) || name == "<error>" {
            return;
        }
        let name_sym = Symbol::intern(name);
        // Check duplicate in enclosing local scopes (JLS §6.4: local variables cannot shadow other locals).
        let prev_decl = self
            .locals
            .iter()
            .rev()
            .find(|b| b.name == name_sym)
            .map(|b| b.decl_span);
        if let Some(prev_span) = prev_decl {
            let mut diag = Diagnostic::error(
                DiagnosticCode::DUPLICATE,
                span,
                format!("variable {name} is already defined in this scope"),
            )
            .with_help("rename this variable or remove the duplicate declaration");
            if !prev_span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    prev_span,
                    format!("previous definition of `{name}` here"),
                ));
            }
            self.diagnostics.push(diag);
            return;
        }
        if !self.scope_marks.is_empty() {
            self.sema.set_local_decl_type(span, ty.clone());
            self.locals.push(LocalBinding {
                name: name_sym,
                capturing_class: Symbol::EMPTY,
                ty,
                is_final,
                is_blank_final,
                const_val,
                decl_span: span,
            });
        }
    }

    fn lookup_own_local(&self, name: &str) -> Option<&LocalBinding> {
        let sym = Symbol::lookup(name)?;
        self.locals.iter().rev().find(|b| b.name == sym)
    }

    fn lookup_enclosing_local(&self, name: &str) -> Option<&LocalBinding> {
        let sym = Symbol::lookup(name)?;
        self.enclosing_locals.iter().rev().find(|b| b.name == sym)
    }

    fn lookup_local(&self, name: &str) -> Option<&LocalBinding> {
        let sym = Symbol::lookup(name)?;
        self.locals
            .iter()
            .rev()
            .find(|b| b.name == sym)
            .or_else(|| self.enclosing_locals.iter().rev().find(|b| b.name == sym))
    }

    fn lookup_local_type(&self, simple_name: &str) -> Option<&str> {
        if self.local_types.is_empty() {
            return None;
        }
        let sym = Symbol::lookup(simple_name)?;
        let &(_, local) = self.local_types.iter().rev().find(|(k, _)| *k == sym)?;
        Some(
            crate::sema::enter::visible_local_type(
                self.table,
                &self.current_class,
                local,
                simple_name,
            )
            .as_str(),
        )
    }

    fn resolve_local_or_type_ref(&mut self, ty_ref: &TypeRef) -> Type {
        self.check_type_annotations(ty_ref);
        self.resolve_local_type(ty_ref)
    }

    /// Resolve a member header type reference that was already resolved and diagnosed in Phase 2
    /// (`enter::resolve_headers`) for non-local classes, routing any duplicate diagnostics to a
    /// temporary scratch bag so Phase 4 never re-emits Phase 2 header errors.
    #[inline]
    fn with_suppressed_suggestions<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.suppress_suggestions += 1;
        let result = f(self);
        self.suppress_suggestions -= 1;
        result
    }

    fn resolve_header_type_ref(&mut self, ty_ref: &TypeRef, already_diagnosed: bool) -> Type {
        self.check_type_annotations(ty_ref);
        if !already_diagnosed {
            return self.resolve_local_type(ty_ref);
        }
        let saved_len = self.diagnostics.items().len();
        let ty = self.with_suppressed_suggestions(|this| this.resolve_local_type(ty_ref));
        self.diagnostics.truncate(saved_len);
        ty
    }

    fn is_poisoned_import(&self, simple: &str) -> bool {
        self.table
            .import_scopes
            .get(&self.file_id)
            .is_some_and(|sc| sc.poisoned_imports.contains(simple))
    }

    fn class_has_error_supertype(&self, internal_name: &str) -> bool {
        let mut cur = Some(Symbol::intern(internal_name));
        let mut depth = 0usize;
        while let Some(sym) = cur
            && depth < 32
        {
            depth += 1;
            let Some(cls) = self.table.get_class_sym(sym) else {
                break;
            };
            if cls.super_class.as_ref().is_some_and(Type::contains_error)
                || cls.interfaces.iter().any(Type::contains_error)
            {
                return true;
            }
            cur = cls.enclosing_class;
        }
        false
    }

    fn resolve_targs(&mut self, targs: &[TypeRef]) -> (Vec<TypeArg>, Vec<Span>, bool) {
        let mut out = Vec::with_capacity(targs.len());
        let mut spans = Vec::with_capacity(targs.len());
        let mut had_prim = false;
        for a in targs {
            spans.push(a.span());
            match a {
                TypeRef::Wildcard { bound, .. } => match bound {
                    None => out.push(TypeArg::Wildcard {
                        upper: None,
                        lower: None,
                    }),
                    Some(crate::ast::WildcardBound::Extends(u)) => {
                        let r = self.resolve_local_type(u);
                        if matches!(r, Type::Primitive(_) | Type::Void) {
                            had_prim = true;
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    u.span(),
                                    "unexpected type",
                                )
                                .with_detail("required: reference")
                                .with_detail(format!("found:    {r}"))
                                .with_help(primitive_arg_help(&r)),
                            );
                            out.push(TypeArg::Wildcard {
                                upper: Some(Arc::new(Type::Error)),
                                lower: None,
                            });
                        } else {
                            out.push(TypeArg::Wildcard {
                                upper: Some(Arc::new(r)),
                                lower: None,
                            });
                        }
                    }
                    Some(crate::ast::WildcardBound::Super(l)) => {
                        let r = self.resolve_local_type(l);
                        if matches!(r, Type::Primitive(_) | Type::Void) {
                            had_prim = true;
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    l.span(),
                                    "unexpected type",
                                )
                                .with_detail("required: reference")
                                .with_detail(format!("found:    {r}"))
                                .with_help(primitive_arg_help(&r)),
                            );
                            out.push(TypeArg::Wildcard {
                                upper: None,
                                lower: Some(Arc::new(Type::Error)),
                            });
                        } else {
                            out.push(TypeArg::Wildcard {
                                upper: None,
                                lower: Some(Arc::new(r)),
                            });
                        }
                    }
                },
                other => {
                    let r = self.resolve_local_type(other);
                    if matches!(r, Type::Primitive(_) | Type::Void) {
                        had_prim = true;
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                other.span(),
                                "unexpected type",
                            )
                            .with_detail("required: reference")
                            .with_detail(format!("found:    {r}"))
                            .with_help(primitive_arg_help(&r)),
                        );
                        out.push(TypeArg::Exact(Type::Error));
                    } else {
                        out.push(TypeArg::Exact(r));
                    }
                }
            }
        }
        (out, spans, had_prim)
    }

    fn type_ref_mentions_local(&self, ty_ref: &TypeRef) -> bool {
        if self.local_types.is_empty() {
            return false;
        }
        match ty_ref {
            TypeRef::Array { element, .. } => self.type_ref_mentions_local(element),
            TypeRef::Wildcard {
                bound:
                    Some(
                        crate::ast::WildcardBound::Extends(inner)
                        | crate::ast::WildcardBound::Super(inner),
                    ),
                ..
            } => self.type_ref_mentions_local(inner),
            TypeRef::Intersection(items, _) | TypeRef::Union(items, _) => {
                items.iter().any(|t| self.type_ref_mentions_local(t))
            }
            TypeRef::Named { segments, .. } => {
                segments
                    .first()
                    .is_some_and(|s| self.lookup_local_type(&s.name.name).is_some())
                    || segments.iter().any(|s| {
                        s.type_args.as_ref().is_some_and(|args| {
                            args.iter().any(|a| self.type_ref_mentions_local(a))
                        })
                    })
            }
            _ => false,
        }
    }

    fn resolve_qualified_type_name(&self, qn: &crate::ast::QualifiedName) -> Option<String> {
        let segs: Vec<&str> = qn.parts.iter().map(|p| p.name.as_str()).collect();
        if let Some((&first, rest)) = segs.split_first()
            && let Some(local) = self.lookup_local_type(first)
        {
            let mut internal = local.to_string();
            for &part in rest {
                internal = find_nested_type_in_hierarchy(self.table, &internal, part)?;
            }
            return Some(internal);
        }
        crate::sema::enter::resolve_type_name(&segs, &self.current_class, self.file_id, self.table)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Resolves array, intersection, union, local, and nested generic type references with owner chaining"
    )]
    fn resolve_local_type(&mut self, ty_ref: &TypeRef) -> Type {
        match ty_ref {
            TypeRef::Array { element, .. } => {
                Type::Array(Arc::new(self.resolve_local_type(element)))
            }
            TypeRef::Intersection(bounds, _) => Type::Intersection(Arc::from(
                bounds
                    .iter()
                    .map(|b| self.resolve_local_type(b))
                    .collect::<Vec<_>>(),
            )),
            TypeRef::Union(alts, _) => Type::Intersection(Arc::from(
                alts.iter()
                    .map(|a| self.resolve_local_type(a))
                    .collect::<Vec<_>>(),
            )),
            TypeRef::Named { segments, span } => {
                if segments.is_empty() {
                    return Type::Error;
                }
                if let Some(seg) = segments.first() {
                    if segments.len() == 1
                        && seg.type_args.is_none()
                        && !self.tv_scope.is_empty()
                        && let Some(sym) = Symbol::lookup(&seg.name.name)
                        && let Some(tv) = self.tv_scope.get(&sym)
                    {
                        return tv.clone();
                    }
                    if let Some(mut internal) =
                        self.lookup_local_type(&seg.name.name).map(str::to_string)
                    {
                        let mut owner = self
                            .table
                            .get_class(&internal)
                            .is_some_and(|c| c.needs_outer_this())
                            .then(|| {
                                infer_inner_class_owner(&internal, &self.current_class, self.table)
                            })
                            .flatten();
                        for (index, part) in segments.iter().enumerate() {
                            if index != 0 {
                                let Some(member) = find_nested_type_in_hierarchy(
                                    self.table,
                                    &internal,
                                    &part.name.name,
                                ) else {
                                    self.diagnostics.push(
                                        Diagnostic::error(
                                            DiagnosticCode::UNRESOLVED,
                                            part.name.span,
                                            "cannot find symbol",
                                        )
                                        .with_detail(format!("symbol:   class {}", part.name.name)),
                                    );
                                    return Type::Error;
                                };
                                internal = member;
                                if !self
                                    .table
                                    .get_class(&internal)
                                    .is_some_and(|c| c.needs_outer_this())
                                {
                                    owner = None;
                                }
                            }
                            if self.table.track_type_uses
                                && let Some(cls) = self.table.get_source_class(&internal)
                            {
                                self.sema.type_uses.push((part.name.span, cls.name_span));
                            }
                            let sym = Symbol::intern(&internal);
                            let mut ct = ClassType::simple_sym(sym);
                            if let Some(targs) = &part.type_args {
                                let (args, arg_spans, had_prim) = self.resolve_targs(targs);
                                if !had_prim {
                                    crate::sema::enter::validate_class_type_args(
                                        self.table,
                                        sym,
                                        None,
                                        owner.as_ref(),
                                        targs.len(),
                                        &args,
                                        &arg_spans,
                                        *span,
                                        self.diagnostics,
                                    );
                                }
                                if !targs.is_empty() {
                                    ct = ClassType::parameterized(sym, args);
                                }
                            } else if self
                                .table
                                .get_class_sym(sym)
                                .is_some_and(|c| !c.type_params.is_empty())
                            {
                                ct.is_raw = true;
                            }
                            if !ct.is_raw
                                && let Some(outer) = owner
                            {
                                ct = ct.with_owner(outer);
                            }
                            owner = Some(ct);
                        }
                        let Some(resolved) = owner else {
                            return Type::Error;
                        };
                        self.sema
                            .local_type_uses
                            .insert(*span, resolved.internal_name);
                        return Type::Class(resolved);
                    }
                }
                // Check if any type argument on ANY segment mentions a local class (e.g. `Outer<Local>.Inner`).
                let has_local_type_arg = !self.local_types.is_empty()
                    && segments.iter().any(|seg| {
                        seg.type_args.as_ref().is_some_and(|args| {
                            args.iter().any(|a| self.type_ref_mentions_local(a))
                        })
                    });
                if has_local_type_arg && let Some(last) = segments.last() {
                    let names: Vec<&str> = segments.iter().map(|s| s.name.name.as_str()).collect();
                    match crate::sema::enter::resolve_type_name_checked(
                        &names,
                        &self.current_class,
                        self.file_id,
                        self.table,
                    ) {
                        crate::sema::enter::TypeNameResolution::Found(internal) => {
                            if self.table.track_type_uses
                                && let Some(cls) = self.table.get_source_class(&internal)
                            {
                                self.sema.type_uses.push((last.name.span, cls.name_span));
                            }
                            let prefix = segments
                                .get(..segments.len().saturating_sub(1))
                                .unwrap_or_default();
                            let owner_ct = if prefix.iter().any(|part| part.type_args.is_some()) {
                                let outer = TypeRef::Named {
                                    segments: prefix.to_vec(),
                                    span: *span,
                                };
                                type_to_class_type(&self.resolve_local_type(&outer))
                            } else {
                                infer_inner_class_owner(&internal, &self.current_class, self.table)
                            };
                            let sym = Symbol::intern(&internal);
                            let mut ct = if let Some(targs) = &last.type_args {
                                let (args, arg_spans, had_prim) = self.resolve_targs(targs);
                                if !had_prim {
                                    crate::sema::enter::validate_class_type_args(
                                        self.table,
                                        sym,
                                        None,
                                        owner_ct.as_ref(),
                                        targs.len(),
                                        &args,
                                        &arg_spans,
                                        *span,
                                        self.diagnostics,
                                    );
                                }
                                if targs.is_empty() {
                                    ClassType::simple_sym(sym)
                                } else {
                                    ClassType::parameterized(sym, args)
                                }
                            } else {
                                let mut c = ClassType::simple_sym(sym);
                                if self
                                    .table
                                    .get_class_sym(sym)
                                    .is_some_and(|cls| !cls.type_params.is_empty())
                                {
                                    c.is_raw = true;
                                }
                                c
                            };
                            if let Some(o) = owner_ct {
                                if self
                                    .table
                                    .get_class_sym(sym)
                                    .is_some_and(|cls| cls.needs_outer_this())
                                {
                                    ct = ct.with_owner(o);
                                } else if prefix.iter().any(|part| part.type_args.is_some()) {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::TYPE_MISMATCH,
                                        *span,
                                        "cannot select a static class from a parameterized type",
                                    ));
                                }
                            }
                            return Type::Class(ct);
                        }
                        crate::sema::enter::TypeNameResolution::Ambiguous(a, b) => {
                            let a_dot = a.replace(['/', '$'], ".");
                            let b_dot = b.replace(['/', '$'], ".");
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::AMBIGUOUS_REFERENCE,
                                    *span,
                                    format!("reference to {} is ambiguous", names.join(".")),
                                )
                                .with_detail(format!("both class {a_dot} and class {b_dot} match"))
                                .with_help(format!(
                                    "add an explicit import (e.g., `import {a_dot};`) or qualify the type name"
                                )),
                            );
                            return Type::Error;
                        }
                        crate::sema::enter::TypeNameResolution::NotFound => {
                            if let [only] = names.as_slice()
                                && self.is_poisoned_import(only)
                            {
                                return Type::Error;
                            }
                            if self.suppress_suggestions > 0 {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED_TYPE,
                                    *span,
                                    "cannot find symbol",
                                ));
                                return Type::Error;
                            }
                            let sugg_span = if let [only] = segments.as_slice() {
                                only.name.span
                            } else {
                                *span
                            };
                            let (help, suggs) = crate::sema::enter::suggest_unresolved_type_infos(
                                &names,
                                sugg_span,
                                &self.current_class,
                                self.file_id,
                                self.table,
                            );
                            let joined = names.join(".");
                            let qualifier = names
                                .split_last()
                                .filter(|(_, init)| !init.is_empty())
                                .map(|(_, init)| init.join("."));
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::UNRESOLVED_TYPE,
                                *span,
                                "cannot find symbol".to_string(),
                            )
                            .with_detail_info(crate::diagnostic::DiagnosticDetail::UnresolvedType {
                                name: joined.clone(),
                                qualifier,
                            })
                            .with_detail(format!("symbol:   class {joined}"))
                            .with_help(help);
                            for s in suggs {
                                diag = diag.with_suggestion(s);
                            }
                            self.diagnostics.push(diag);
                            return Type::Error;
                        }
                    }
                }
                let sink = if self.table.track_type_uses {
                    TypeUseSink::Unit(&mut self.sema.type_uses)
                } else {
                    TypeUseSink::Ignore
                };
                resolve_type_ref_recording(
                    ty_ref,
                    &self.current_class,
                    self.file_id,
                    &self.tv_scope,
                    self.table,
                    self.diagnostics,
                    sink,
                )
            }
            _ => {
                let sink = if self.table.track_type_uses {
                    TypeUseSink::Unit(&mut self.sema.type_uses)
                } else {
                    TypeUseSink::Ignore
                };
                resolve_type_ref_recording(
                    ty_ref,
                    &self.current_class,
                    self.file_id,
                    &self.tv_scope,
                    self.table,
                    self.diagnostics,
                    sink,
                )
            }
        }
    }

    fn check_enum_constants(&mut self, internal_name: &str, d: &crate::ast::EnumDecl) {
        // Check enum constant constructor arguments against the enum's `<init>` constructors
        // so poly expressions (e.g. lambdas in `Operators.java: BYTE(syms -> syms.byteType)`) get target types!
        // Enums are implicitly static: isolate from any enclosing method locals/type variables.
        let prev_class = std::mem::replace(&mut self.current_class, internal_name.to_owned());
        let prev_static = self.in_static_context;
        let prev_locals = std::mem::take(&mut self.locals);
        let prev_scope_marks = std::mem::take(&mut self.scope_marks);
        let prev_enclosing_locals = std::mem::take(&mut self.enclosing_locals);
        let prev_tv = std::mem::take(&mut self.tv_scope);
        let prev_control = std::mem::take(&mut self.control_frames);
        let prev_switches = std::mem::take(&mut self.switch_contexts);
        let prev_member_ctx = std::mem::replace(
            &mut self.member_context,
            MemberContext::FieldInit { is_static: true },
        );
        let prev_init_static = self.initializing_static.take();
        let prev_field_init = self.field_initializer.take();
        let prev_early = std::mem::take(&mut self.early);
        let prev_early_enc = std::mem::take(&mut self.early_enclosing);
        let prev_inv_switch = self.invocation_switch.take();
        self.in_static_context = true;
        let enum_ct = ClassType::simple(internal_name.to_owned());
        for c in &d.constants {
            self.check_annotations_for_target(&c.annotations, "FIELD");
            self.initializing_static = Some(true);
            self.field_initializer = Some(c.span);
            if let Some((resolution, _)) =
                self.resolve_call_ext(&enum_ct, "<init>", &[], &c.args, None, c.span, true, true)
            {
                let throws = std::mem::take(&mut self.last_call_throws);
                if !throws.is_empty() {
                    self.sema.ctor_call_throws.insert(c.span, throws);
                }
                self.sema.ctor_call_resolutions.insert(c.span, resolution);
            }
            self.initializing_static = None;
            self.field_initializer = None;
            if let Some(body) = c.body.as_ref() {
                let anon_idx = self.next_anon_index(internal_name);
                let anon_name = self
                    .table
                    .local_class_names
                    .get(&(self.file_id, c.span))
                    .map_or_else(
                        || format!("{internal_name}${anon_idx}"),
                        ToString::to_string,
                    );
                self.check_class_members(&anon_name, body);
            }
        }
        self.invocation_switch = prev_inv_switch;
        self.early_enclosing = prev_early_enc;
        self.early = prev_early;
        self.field_initializer = prev_field_init;
        self.initializing_static = prev_init_static;
        self.member_context = prev_member_ctx;
        self.switch_contexts = prev_switches;
        self.control_frames = prev_control;
        self.tv_scope = prev_tv;
        self.enclosing_locals = prev_enclosing_locals;
        self.scope_marks = prev_scope_marks;
        self.locals = prev_locals;
        self.in_static_context = prev_static;
        self.current_class = prev_class;
    }

    fn has_safe_varargs_annotation(&self, anns: &[crate::ast::Annotation]) -> bool {
        anns.iter().any(|a| {
            a.name.parts.last().is_some_and(|p| p.name == "SafeVarargs") && {
                let parts: smallvec::SmallVec<&str, 4> =
                    a.name.parts.iter().map(|p| p.name.as_str()).collect();
                crate::sema::enter::resolve_type_name(
                    &parts,
                    &self.current_class,
                    self.file_id,
                    self.table,
                )
                .as_deref()
                    == Some("java/lang/SafeVarargs")
            }
        })
    }

    fn check_raw_type_warning(&mut self, ty_ref: &TypeRef, resolved: &Type) {
        if !self.is_lint_active("rawtypes") {
            return;
        }
        match (ty_ref, resolved) {
            (TypeRef::Array { element, .. }, Type::Array(elem_ty)) => {
                self.check_raw_type_warning(element, elem_ty);
            }
            (TypeRef::Named { segments, span }, Type::Class(ct)) => {
                if ct.is_raw && segments.last().is_some_and(|s| s.type_args.is_none()) {
                    self.emit_lint_warning(
                        "rawtypes",
                        *span,
                        format!(
                            "found raw type: {}",
                            ct.internal_name.replace(['/', '$'], ".")
                        ),
                    );
                } else if let Some(last) = segments.last()
                    && let Some(targs) = &last.type_args
                {
                    for (tref, targ) in targs.iter().zip(ct.args.iter()) {
                        match (tref, targ) {
                            (
                                TypeRef::Wildcard {
                                    bound:
                                        Some(
                                            crate::ast::WildcardBound::Extends(inner)
                                            | crate::ast::WildcardBound::Super(inner),
                                        ),
                                    ..
                                },
                                TypeArg::Wildcard {
                                    upper: Some(bound_ty),
                                    ..
                                }
                                | TypeArg::Wildcard {
                                    lower: Some(bound_ty),
                                    ..
                                },
                            ) => {
                                self.check_raw_type_warning(inner, bound_ty);
                            }
                            (inner, TypeArg::Exact(inner_ty)) => {
                                self.check_raw_type_warning(inner, inner_ty);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checks declaration annotations, serial/rawtypes lints, and delegates to kind-specific type checkers"
    )]
    fn check_type_decl(&mut self, decl: &TypeDecl, pkg: &str, enclosing: Option<&str>) {
        let Some(name_ident) = decl.name() else {
            return;
        };
        let decl_anns = match decl {
            TypeDecl::Class(d) => d.modifiers.annotations.as_slice(),
            TypeDecl::Interface(d) => d.modifiers.annotations.as_slice(),
            TypeDecl::Enum(d) => d.modifiers.annotations.as_slice(),
            TypeDecl::Annotation(d) => d.modifiers.annotations.as_slice(),
            TypeDecl::Record(d) => d.modifiers.annotations.as_slice(),
            TypeDecl::Error(_) => &[],
        };
        let ann_state = self.push_decl_annotations(decl_anns);
        let internal_name = if let Some(enc) = enclosing {
            format!("{enc}${}", name_ident.name)
        } else if pkg.is_empty() {
            name_ident.name.as_str().to_string()
        } else {
            format!("{pkg}/{}", name_ident.name)
        };

        let type_target = if matches!(decl, TypeDecl::Annotation(_)) {
            "ANNOTATION_TYPE"
        } else {
            "TYPE"
        };
        // The scope of member types starts at the class body (JLS 6.3).
        // A nested class cannot shadow an import on its own declaration.
        let prev = std::mem::replace(
            &mut self.current_class,
            enclosing.unwrap_or(&internal_name).to_owned(),
        );
        self.check_annotations_for_target(decl_anns, type_target);
        self.current_class.clone_from(&internal_name);
        self.check_header_annotations(decl);
        if self.lint_enabled
            && let Some(cls) = self.table.get_class(&internal_name)
        {
            if self.is_lint_active("serial")
                && cls.kind == ClassKind::Class
                && is_erased_subtype(
                    self.table,
                    cls.internal_name,
                    Symbol::intern("java/io/Serializable"),
                )
            {
                let svuid = Symbol::intern("serialVersionUID");
                match cls.fields.iter().find(|f| f.name == svuid) {
                    None => {
                        self.emit_lint_warning(
                            "serial",
                            name_ident.span,
                            format!(
                                "serializable class {} has no definition of serialVersionUID",
                                cls.internal_name.replace(['/', '$'], ".")
                            ),
                        );
                    }
                    Some(f)
                        if !f.is_static()
                            || !f.is_final()
                            || f.ty != Type::Primitive(PrimitiveKind::Long) =>
                    {
                        self.emit_lint_warning(
                            "serial",
                            f.span,
                            "serialVersionUID must be static final long",
                        );
                    }
                    Some(_) => {}
                }
            }
            if self.is_lint_active("rawtypes") {
                match decl {
                    TypeDecl::Class(d) => {
                        if let (Some(ext_ref), Some(sup_ty)) = (&d.extends, &cls.super_class) {
                            self.check_raw_type_warning(ext_ref, sup_ty);
                        }
                        for (iref, ity) in d.implements.iter().zip(cls.interfaces.iter()) {
                            self.check_raw_type_warning(iref, ity);
                        }
                    }
                    TypeDecl::Interface(d) => {
                        for (iref, ity) in d.extends.iter().zip(cls.interfaces.iter()) {
                            self.check_raw_type_warning(iref, ity);
                        }
                    }
                    TypeDecl::Enum(d) => {
                        for (iref, ity) in d.implements.iter().zip(cls.interfaces.iter()) {
                            self.check_raw_type_warning(iref, ity);
                        }
                    }
                    TypeDecl::Record(d) => {
                        for (iref, ity) in d.implements.iter().zip(cls.interfaces.iter()) {
                            self.check_raw_type_warning(iref, ity);
                        }
                        for (comp, rc) in d.components.iter().zip(cls.record_components.iter()) {
                            self.check_raw_type_warning(&comp.ty, &rc.ty);
                        }
                    }
                    TypeDecl::Annotation(_) | TypeDecl::Error(_) => {}
                }
            }
        }
        self.current_class = prev;
        let members = match decl {
            TypeDecl::Class(d) => d.members.as_slice(),
            TypeDecl::Interface(d) => d.members.as_slice(),
            TypeDecl::Enum(d) => {
                self.check_enum_constants(&internal_name, d);
                d.members.as_slice()
            }
            TypeDecl::Annotation(d) => {
                self.check_annotation_decl(&internal_name, d);
                d.members.as_slice()
            }
            TypeDecl::Record(d) => {
                self.check_record(&internal_name, d);
                d.members.as_slice()
            }
            TypeDecl::Error(_) => return,
        };

        self.check_class_members(&internal_name, members);
        self.pop_decl_annotations(ann_state);
    }

    /// JLS §8.10.4.2: compact constructors cannot contain `return` statements.
    /// (Assignments to `this.<comp>` are checked uniformly by `check_variable_write`.)
    fn check_compact_ctor_block(&mut self, block: &Block) {
        for &sid in self.arena.stmt_list(block.stmts) {
            self.check_compact_ctor_stmt(sid);
        }
    }

    fn check_compact_ctor_stmt(&mut self, sid: StmtId) {
        match self.arena.stmt(sid) {
            Stmt::Return { span, .. } => {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::FLOW,
                        *span,
                        "compact constructor must not have return statements",
                    )
                    .with_help(
                        "remove `return;` from the compact constructor (component fields are assigned automatically at the end)",
                    ),
                );
            }
            Stmt::Block(b) => self.check_compact_ctor_block(b),
            Stmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.check_compact_ctor_stmt(*then_branch);
                if let Some(e) = *else_branch {
                    self.check_compact_ctor_stmt(e);
                }
            }
            Stmt::While { body, .. }
            | Stmt::DoWhile { body, .. }
            | Stmt::Labeled { stmt: body, .. } => {
                self.check_compact_ctor_stmt(*body);
            }
            Stmt::For(f) => {
                self.check_compact_ctor_stmt(f.body);
            }
            Stmt::EnhancedFor(ef) => {
                self.check_compact_ctor_stmt(ef.body);
            }
            Stmt::Synchronized(s) => {
                self.check_compact_ctor_block(&s.body);
            }
            Stmt::Try(t) => {
                self.check_compact_ctor_block(&t.body);
                for c in &t.catches {
                    self.check_compact_ctor_block(&c.body);
                }
                if let Some(fin) = &t.finally {
                    self.check_compact_ctor_block(fin);
                }
            }
            Stmt::Switch(sw) => {
                for arm in &sw.arms {
                    match &arm.body {
                        SwitchArmBody::Block(b) => self.check_compact_ctor_block(b),
                        SwitchArmBody::Stmts(ss) => {
                            for &s in self.arena.stmt_list(*ss) {
                                self.check_compact_ctor_stmt(s);
                            }
                        }
                        SwitchArmBody::Expr(_) | SwitchArmBody::Throw(_, _) => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn check_class_members(&mut self, internal_name: &str, members: &[MemberDecl]) {
        self.check_class_members_inner(internal_name, members, false);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Validates JLS §9.6 annotation elements, return types, cycles, and @Repeatable container contract"
    )]
    fn check_annotation_decl(&mut self, internal: &str, decl: &crate::ast::AnnotationTypeDecl) {
        let Some(cls) = self.table.get_class(internal) else {
            return;
        };
        let prev = std::mem::replace(&mut self.current_class, internal.to_string());
        if let Some(targets) = &cls.annotation_targets {
            let mut seen = AHashSet::new();
            for target in targets {
                if !seen.insert(target) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::DUPLICATE,
                        decl.name.span,
                        format!("repeated annotation target: {target}"),
                    ));
                }
            }
        }
        for member in &decl.members {
            if let MemberDecl::Method(m) = member {
                if !m.params.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::SYNTAX,
                            m.name.span,
                            "annotation type element cannot have parameters",
                        )
                        .with_help("remove the parameters from this `@interface` element method"),
                    );
                }
                if !m.throws.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::SYNTAX,
                            m.name.span,
                            "annotation type element cannot declare exceptions",
                        )
                        .with_help(
                            "remove the `throws` clause from this `@interface` element method",
                        ),
                    );
                }
                if !m.type_params.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::SYNTAX,
                            m.name.span,
                            "annotation type element cannot have type parameters",
                        )
                        .with_help(
                            "remove the type parameters from this `@interface` element method",
                        ),
                    );
                }
                // JLS §9.6.1: an annotation type element must not have the same signature as
                // any method declared in `java.lang.Object` or `java.lang.annotation.Annotation`.
                if m.params.is_empty()
                    && matches!(
                        m.name.name.as_str(),
                        "toString"
                            | "hashCode"
                            | "getClass"
                            | "notify"
                            | "notifyAll"
                            | "wait"
                            | "clone"
                            | "finalize"
                            | "annotationType"
                    )
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::OVERRIDE,
                            m.name.span,
                            format!(
                                "annotation type element '{}' cannot override method in java.lang.Object or java.lang.annotation.Annotation",
                                m.name.name
                            ),
                        )
                        .with_help(
                            "rename this annotation element so it does not clash with methods inherited from `Object` or `Annotation`",
                        ),
                    );
                }
                if let Some(msym) = cls.methods.iter().find(|ms| ms.span == m.name.span) {
                    let ret = &msym.return_type;
                    if !self.is_valid_annotation_element_type(ret) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                m.return_type.span(),
                                format!("invalid type {ret} for annotation member"),
                            )
                            .with_help(
                                "annotation elements must return a primitive, `String`, `Class`, enum, annotation, or 1-D array of one of those types",
                            ),
                        );
                    }
                    // JLS §9.6.1: detect cyclic annotation type elements (direct or indirect).
                    let target_ann = match ret {
                        Type::Array(elem) => elem.as_ref(),
                        other => other,
                    };
                    if let Type::Class(ct) = target_ann
                        && self.annotation_reaches(ct.internal_name, cls.internal_name)
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::CYCLE,
                                m.return_type.span(),
                                "cyclic annotation element type",
                            )
                            .with_help("break the cycle between annotation type elements"),
                        );
                    }
                }
            }
        }
        // JLS §9.6.3: validate `@Repeatable(Container.class)` container contract.
        if let Some(container_name) = &cls.repeatable_container {
            let retention_rank = |r: Option<&str>| -> u8 {
                match r {
                    Some("SOURCE") => 0,
                    Some("RUNTIME") => 2,
                    _ => 1, // CLASS is the default retention policy
                }
            };
            let target_covered = |t_targets: &[String], c_target: &str| -> bool {
                t_targets.iter().any(|t| {
                    t == c_target
                        || (c_target == "ANNOTATION_TYPE" && (t == "TYPE" || t == "TYPE_USE"))
                        || (c_target == "TYPE" && t == "TYPE_USE")
                        || (c_target == "TYPE_PARAMETER" && t == "TYPE_USE")
                })
            };
            let targets_compatible = |t_opt: Option<&[String]>, c_opt: Option<&[String]>| -> bool {
                const DEFAULT_TARGETS: &[&str] = &[
                    "TYPE",
                    "FIELD",
                    "METHOD",
                    "PARAMETER",
                    "CONSTRUCTOR",
                    "LOCAL_VARIABLE",
                    "ANNOTATION_TYPE",
                    "PACKAGE",
                ];
                match (t_opt, c_opt) {
                    (None, None) => true,
                    (None, Some(c_set)) => c_set
                        .iter()
                        .all(|c| c != "TYPE_PARAMETER" && c != "TYPE_USE"),
                    (Some(t_set), None) => DEFAULT_TARGETS.iter().all(|c| target_covered(t_set, c)),
                    (Some(t_set), Some(c_set)) => c_set.iter().all(|c| target_covered(t_set, c)),
                }
            };
            let container_cls = self.table.get_class(container_name);
            let valid_structure = container_cls.as_ref().is_some_and(|ccls| {
                ccls.kind == ClassKind::Annotation
                    && ccls.methods.iter().any(|m| {
                        m.name == "value"
                            && m.params.is_empty()
                            && matches!(
                                &m.return_type,
                                Type::Array(elem)
                                    if matches!(
                                        elem.as_ref(),
                                        Type::Class(ct) if ct.internal_name == cls.internal_name
                                    )
                            )
                    })
                    && ccls
                        .methods
                        .iter()
                        .all(|m| m.name == "value" || !m.is_abstract() || m.has_default_value)
            });
            let container_dot = container_name.replace(['/', '$'], ".");
            if !valid_structure {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        decl.name.span,
                        format!("invalid @Repeatable container annotation {container_dot}"),
                    )
                    .with_help(format!(
                        "container annotation must be an `@interface` declaring `{}[] value()` and defaults for all other elements",
                        cls.simple_name
                    )),
                );
            } else if let Some(ccls) = container_cls {
                if retention_rank(ccls.retention.as_deref())
                    < retention_rank(cls.retention.as_deref())
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            decl.name.span,
                            format!(
                                "retention of containing annotation {container_dot} is shorter than the retention of repeatable annotation {}",
                                cls.simple_name
                            ),
                        )
                        .with_help(
                            "give the container annotation a `@Retention` policy at least as long as the repeatable annotation",
                        ),
                    );
                }
                if !targets_compatible(
                    cls.annotation_targets.as_deref(),
                    ccls.annotation_targets.as_deref(),
                ) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            decl.name.span,
                            format!(
                                "target of container annotation {container_dot} is not a subset of target of repeated annotation {}",
                                cls.simple_name
                            ),
                        )
                        .with_help(
                            "restrict `@Target` on the container annotation to a subset of the repeatable annotation's `@Target`",
                        ),
                    );
                }
                if cls.documented && !ccls.documented {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            decl.name.span,
                            format!(
                                "container annotation {container_dot} is not @Documented while repeated annotation {} is",
                                cls.simple_name
                            ),
                        )
                        .with_help("add `@Documented` to the container annotation"),
                    );
                }
                if cls.inherited && !ccls.inherited {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            decl.name.span,
                            format!(
                                "container annotation {container_dot} is not @Inherited while repeated annotation {} is",
                                cls.simple_name
                            ),
                        )
                        .with_help("add `@Inherited` to the container annotation"),
                    );
                }
            }
        }
        self.current_class = prev;
    }

    fn is_valid_annotation_element_type(&self, ty: &Type) -> bool {
        let base = match ty {
            Type::Array(elem) => {
                if matches!(elem.as_ref(), Type::Array(_)) {
                    return false;
                }
                elem.as_ref()
            }
            other => other,
        };
        match base {
            Type::Error | Type::Primitive(_) => true,
            Type::Class(ct) => {
                ct.internal_name == Symbol::STRING
                    || ct.internal_name == Symbol::CLASS
                    || self
                        .table
                        .get_class_sym(ct.internal_name)
                        .is_some_and(|c| matches!(c.kind, ClassKind::Enum | ClassKind::Annotation))
            }
            _ => false,
        }
    }

    fn annotation_reaches(&self, start: Symbol, target: Symbol) -> bool {
        let mut stack = vec![start];
        let mut visited: AHashSet<Symbol> = AHashSet::new();
        while let Some(cur) = stack.pop() {
            if cur == target {
                return true;
            }
            if !visited.insert(cur) {
                continue;
            }
            let Some(cls) = self.table.get_class_sym(cur) else {
                continue;
            };
            if cls.kind != ClassKind::Annotation {
                continue;
            }
            for m in &cls.methods {
                let elem = match &m.return_type {
                    Type::Array(e) => e.as_ref(),
                    other => other,
                };
                if let Type::Class(ct) = elem {
                    stack.push(ct.internal_name);
                }
            }
        }
        false
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Validates JLS §8.10 record fields, initializers, native methods, canonical/compact/non-canonical constructors, and accessors"
    )]
    fn check_record(&mut self, internal: &str, decl: &crate::ast::RecordDecl) {
        let Some(cls) = self.table.get_class(internal) else {
            return;
        };
        let types: Vec<_> = cls
            .record_components
            .iter()
            .map(|rc| rc.ty.clone())
            .collect();
        let canonical = method_descriptor(&types, &Type::Void);
        let varargs = decl.components.last().is_some_and(|c| c.is_varargs);

        for member in &decl.members {
            match member {
                MemberDecl::Field(f) if !f.modifiers.flags.contains(ModifierFlags::STATIC) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::MODIFIER,
                            f.span,
                            "field declaration must be static in a record",
                        )
                        .with_help(
                            "declare instance state as a record header component, or mark the field `static`",
                        ),
                    );
                }
                MemberDecl::Initializer {
                    is_static: false,
                    span,
                    ..
                } => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::MODIFIER,
                            *span,
                            "instance initializers not allowed in records",
                        )
                        .with_help(
                            "move instance validation into a compact or canonical constructor",
                        ),
                    );
                }
                MemberDecl::Method(m) if m.modifiers.flags.contains(ModifierFlags::NATIVE) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::MODIFIER,
                            m.modifiers.span,
                            "modifier native not allowed here",
                        )
                        .with_help("`native` methods are not permitted inside record declarations"),
                    );
                }
                MemberDecl::Constructor(c) => {
                    let is_canonical = cls
                        .methods
                        .iter()
                        .find(|m| m.is_constructor() && m.span == c.name.span)
                        .is_some_and(|m| m.descriptor == canonical.as_str());
                    if is_canonical {
                        if self.arena.stmt_list(c.body.stmts).iter().any(|&sid| {
                            matches!(self.arena.stmt(sid), Stmt::ExplicitConstructorCall(_))
                        }) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::FLOW,
                                c.name.span,
                                "canonical constructor must not contain an explicit constructor invocation",
                            ));
                        }
                    } else {
                        let calls_this = self.arena.stmt_list(c.body.stmts).iter().any(|&sid| {
                            matches!(
                                self.arena.stmt(sid),
                                Stmt::ExplicitConstructorCall(call) if !call.is_super
                            )
                        });
                        if !calls_this {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::FLOW,
                                    c.name.span,
                                    "constructor is not canonical, so its first statement must invoke another constructor",
                                )
                                .with_help(
                                    "delegate to the canonical constructor (or another constructor) with `this(...)`",
                                ),
                            );
                        }
                    }
                }
                MemberDecl::CompactConstructor(cc) => {
                    self.check_compact_ctor_block(&cc.body);
                }
                _ => {}
            }
        }
        for m in &cls.methods {
            if m.is_constructor() && m.descriptor == canonical.as_str() {
                let required = crate::sema::enter::constructor_access(&cls);
                if crate::sema::hierarchy_check::visibility_rank(m.access_flags)
                    < crate::sema::hierarchy_check::visibility_rank(required)
                    || m.params != types
                    || m.is_varargs() != varargs
                    || !m.type_params.is_empty()
                    || !m.throws.is_empty()
                    || !m
                        .param_names
                        .iter()
                        .eq(cls.record_components.iter().map(|c| &c.name))
                {
                    let msg = format!(
                        "invalid canonical constructor in record {}",
                        cls.simple_name
                    );
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::MODIFIER, m.span, msg)
                            .with_help("match component names, types and variable arity, and provide at least the visibility of the record"),
                    );
                }
            } else if m.params.is_empty()
                && let Some(rc) = cls.record_components.iter().find(|rc| m.name == rc.name)
                && (!m.is_public()
                    || m.is_static()
                    || !m.type_params.is_empty()
                    || !m.throws.is_empty()
                    || m.return_type != rc.ty)
            {
                let msg = format!("invalid accessor method in record {}", cls.simple_name);
                self.diagnostics.push(
                    Diagnostic::error(DiagnosticCode::MODIFIER, m.span, msg)
                        .with_help("declare a public instance accessor with the component's return type and no type parameters or throws clause"),
                );
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checks all member declarations (fields, initializers, methods, constructors, nested types) in one pass"
    )]
    fn check_class_members_inner(
        &mut self,
        internal_name: &str,
        members: &[MemberDecl],
        inherit_enclosing_locals: bool,
    ) {
        let prev_class = std::mem::replace(&mut self.current_class, internal_name.to_string());
        let prev_tv = self.tv_scope.clone();
        let prev_return = std::mem::replace(&mut self.return_type, Type::Void);
        let prev_static = self.in_static_context;
        let prev_locals = std::mem::take(&mut self.locals);
        let prev_scope_marks = std::mem::take(&mut self.scope_marks);
        let prev_control = std::mem::take(&mut self.control_frames);
        let prev_switches = std::mem::take(&mut self.switch_contexts);
        let prev_inv_switch = self.invocation_switch.take();
        let prev_initializer = self.field_initializer.take();
        let prev_kind = self.initializing_static.take();
        let prev_member_ctx = std::mem::replace(&mut self.member_context, MemberContext::Other);
        let prev_enclosing_len = self.enclosing_locals.len();
        if inherit_enclosing_locals {
            let capturing_class = Symbol::intern(internal_name);
            self.enclosing_locals
                .extend(prev_locals.iter().cloned().map(|mut binding| {
                    binding.capturing_class = capturing_class;
                    binding
                }));
        }

        if let Some(cls) = self.table.get_class(internal_name) {
            self.sema.signature_dependencies.extend(
                cls.super_class
                    .iter()
                    .chain(&cls.interfaces)
                    .map(Type::internal_symbol)
                    .filter(|&name| {
                        name != Symbol::OBJECT
                            && !(name == Symbol::RECORD
                                && cls.kind == ClassKind::Record
                                && !self.version.supports_records())
                    }),
            );
            if !inherit_enclosing_locals && (!cls.is_inner_class() || cls.is_in_static_context) {
                self.tv_scope.clear();
            }
            self.tv_scope
                .extend(make_type_var_map(&cls.type_params, cls.internal_name));
        }

        let pkg = self
            .table
            .get_class(internal_name)
            .map_or_else(String::new, |c| c.package.as_str().to_string());

        let mut has_explicit_ctor = false;
        let saved_early = std::mem::take(&mut self.early);
        if saved_early {
            self.early_enclosing.push(Symbol::intern(&prev_class));
        }
        let saved_call = self.ctor_call.take();
        let mut delegates = AHashMap::new();
        // Local classes in a static context are still inner classes for JLS 8.1.3.
        let restrict_statics = self.version < SourceVersion::Java16
            && self.table.get_class(internal_name).is_some_and(|cls| {
                cls.enclosing_class.is_some()
                    && cls.kind == ClassKind::Class
                    && !cls.source_modifiers.contains(ModifierFlags::STATIC)
            });
        let header_already_diagnosed = !inherit_enclosing_locals;
        for member in members {
            match member {
                MemberDecl::Field(f) => {
                    let is_static = f.modifiers.flags.contains(ModifierFlags::STATIC)
                        || self
                            .table
                            .get_class(internal_name)
                            .is_some_and(|c| c.is_interface());
                    let saved_tv = is_static.then(|| std::mem::take(&mut self.tv_scope));
                    self.in_static_context = is_static;
                    self.member_context = MemberContext::FieldInit { is_static };
                    self.check_typed_annotations(&f.modifiers.annotations, "FIELD", &f.ty, 0);
                    let ann_state = self.push_decl_annotations(&f.modifiers.annotations);
                    let base_ty = self.resolve_header_type_ref(&f.ty, header_already_diagnosed);
                    self.check_raw_type_warning(&f.ty, &base_ty);
                    for decl in &f.declarators {
                        let mut ty = base_ty.clone();
                        for _ in 0..decl.extra_dims {
                            ty = Type::Array(Arc::new(ty));
                        }
                        if let Some(init) = decl.init {
                            self.initializing_static = Some(is_static);
                            self.field_initializer = Some(decl.name.span);
                            let init_ty = self.check_expr(init, Some(&ty));
                            self.field_initializer = None;
                            self.initializing_static = None;
                            self.check_assignable(&ty, &init_ty, init);
                        }
                        if restrict_statics
                            && is_static
                            && !(f.modifiers.flags.contains(ModifierFlags::FINAL)
                                && (ty.is_primitive() || ty.is_string())
                                && decl
                                    .init
                                    .is_some_and(|init| self.sema.get_const(init).is_some()))
                        {
                            self.inner_static_error(decl.name.span);
                        }
                    }
                    if let Some(scope) = saved_tv {
                        self.tv_scope = scope;
                    }
                    self.pop_decl_annotations(ann_state);
                }
                MemberDecl::Initializer {
                    is_static, block, ..
                } => {
                    if restrict_statics && *is_static {
                        self.inner_static_error(block.span);
                    }
                    let saved_tv = is_static.then(|| std::mem::take(&mut self.tv_scope));
                    self.in_static_context = *is_static;
                    self.initializing_static = Some(*is_static);
                    self.member_context = if *is_static {
                        MemberContext::StaticInit
                    } else {
                        MemberContext::InstanceInit
                    };
                    self.return_type = Type::Void;
                    self.push_scope();
                    self.check_block(block);
                    self.pop_scope();
                    self.initializing_static = None;
                    if let Some(scope) = saved_tv {
                        self.tv_scope = scope;
                    }
                }
                MemberDecl::Method(m) => {
                    self.in_static_context = m.modifiers.flags.contains(ModifierFlags::STATIC);
                    self.member_context = MemberContext::Method;
                    let saved_tv = if m.modifiers.flags.contains(ModifierFlags::STATIC) {
                        std::mem::take(&mut self.tv_scope)
                    } else {
                        self.tv_scope.clone()
                    };
                    if !m.type_params.is_empty() {
                        let saved_len = self.diagnostics.items().len();
                        crate::sema::enter::resolve_method_type_params(
                            &m.type_params,
                            internal_name,
                            self.file_id,
                            &mut self.tv_scope,
                            self.table,
                            self.diagnostics,
                        );
                        if header_already_diagnosed {
                            self.diagnostics.truncate(saved_len);
                        }
                    }
                    self.check_typed_annotations(
                        &m.modifiers.annotations,
                        "METHOD",
                        &m.return_type,
                        0,
                    );
                    self.check_formals(m.receiver_param.as_ref(), &m.params, false);
                    self.check_type_parameters(&m.type_params);
                    if m.body.is_none() {
                        if m.default_value.is_none() {
                            self.check_type_annotations(&m.return_type);
                        }
                        for p in &m.params {
                            self.check_type_annotations(&p.ty);
                        }
                        for thrown in &m.throws {
                            self.check_type_annotations(thrown);
                        }
                    }
                    let ann_state = self.push_decl_annotations(&m.modifiers.annotations);
                    if let Some(val) = &m.default_value {
                        let expected = self.resolve_local_or_type_ref(&m.return_type);
                        self.check_annotation_value(val, &expected);
                    }
                    if restrict_statics && m.modifiers.flags.contains(ModifierFlags::STATIC) {
                        self.inner_static_error(m.name.span);
                    }
                    self.check_method_declaration(m);
                    self.check_method_safe_varargs(m);
                    if let Some(body) = m.body.as_ref() {
                        if !m.throws.is_empty() {
                            let resolved_throws: Vec<Type> = m
                                .throws
                                .iter()
                                .map(|tr| {
                                    self.resolve_header_type_ref(tr, header_already_diagnosed)
                                })
                                .collect();
                            self.sema.member_throws.insert(m.span, resolved_throws);
                        }
                        let mut ret_ty =
                            self.resolve_header_type_ref(&m.return_type, header_already_diagnosed);
                        self.check_raw_type_warning(&m.return_type, &ret_ty);
                        for _ in 0..m.extra_return_dims {
                            ret_ty = Type::Array(Arc::new(ret_ty));
                        }
                        self.return_type = ret_ty;
                        self.push_scope();
                        for p in &m.params {
                            let mut p_ty =
                                self.resolve_header_type_ref(&p.ty, header_already_diagnosed);
                            self.check_raw_type_warning(&p.ty, &p_ty);
                            for _ in 0..p.extra_dims {
                                p_ty = Type::Array(Arc::new(p_ty));
                            }
                            if p.is_varargs {
                                p_ty = Type::Array(Arc::new(p_ty));
                            }
                            self.declare_local(
                                &p.name.name,
                                p_ty,
                                p.modifiers.flags.contains(ModifierFlags::FINAL),
                                None,
                                p.name.span,
                            );
                        }
                        self.check_block(body);
                        self.pop_scope();
                    } else if self.is_lint_active("rawtypes")
                        && let Some(owner) = self.table.get_class(internal_name)
                        && let Some(msym) = owner.methods.iter().find(|ms| ms.span == m.name.span)
                    {
                        self.check_raw_type_warning(&m.return_type, &msym.return_type);
                        for (p, p_ty) in m.params.iter().zip(msym.params.iter()) {
                            let base = if p.is_varargs
                                && let Type::Array(elem) = p_ty
                            {
                                elem.as_ref()
                            } else {
                                p_ty
                            };
                            self.check_raw_type_warning(&p.ty, base);
                        }
                    }
                    self.tv_scope = saved_tv;
                    self.pop_decl_annotations(ann_state);
                }
                MemberDecl::Constructor(c) => {
                    has_explicit_ctor = true;
                    self.in_static_context = false;
                    self.member_context = MemberContext::Constructor;
                    let saved_tv = self.tv_scope.clone();
                    if !c.type_params.is_empty() {
                        let saved_len = self.diagnostics.items().len();
                        crate::sema::enter::resolve_method_type_params(
                            &c.type_params,
                            internal_name,
                            self.file_id,
                            &mut self.tv_scope,
                            self.table,
                            self.diagnostics,
                        );
                        if header_already_diagnosed {
                            self.diagnostics.truncate(saved_len);
                        }
                    }
                    self.check_annotations_for_target(&c.modifiers.annotations, "CONSTRUCTOR");
                    self.check_constructor_modifiers(&c.modifiers);
                    self.check_formals(c.receiver_param.as_ref(), &c.params, true);
                    self.check_type_parameters(&c.type_params);
                    let ann_state = self.push_decl_annotations(&c.modifiers.annotations);
                    self.return_type = Type::Void;
                    if !c.throws.is_empty() {
                        let resolved_throws: Vec<Type> = c
                            .throws
                            .iter()
                            .map(|tr| self.resolve_header_type_ref(tr, header_already_diagnosed))
                            .collect();
                        self.sema.member_throws.insert(c.span, resolved_throws);
                    }
                    let ctor_stmts = self.arena.stmt_list(c.body.stmts);
                    let invocation = ctor_stmts.iter().position(|&id| {
                        matches!(self.arena.stmt(id), Stmt::ExplicitConstructorCall(_))
                    });
                    let has_explicit_ctor_call = invocation.is_some();
                    if let Some(index) = invocation
                        && let Some(&id) = ctor_stmts.get(index)
                    {
                        let span = self.arena.stmt(id).span();
                        self.ctor_call = Some(span);
                        if index > 0 && !self.version.supports_flexible_constructors() {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::ACCESS,
                                    span,
                                    "constructor invocation must be first before Java 25",
                                )
                                .with_help(
                                    "move `super(...)` / `this(...)` to the first statement, or compile with `--release 25`",
                                ),
                            );
                        }
                    }
                    if !has_explicit_ctor_call
                        && let Some(cls) = self.table.get_class(internal_name)
                    {
                        self.check_implicit_super_call(&cls, c.name.span);
                    }
                    let has_safe_varargs =
                        self.has_safe_varargs_annotation(&c.modifiers.annotations);
                    let ctor_is_varargs = c.params.last().is_some_and(|p| p.is_varargs);
                    if has_safe_varargs && !ctor_is_varargs {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                c.name.span,
                                format!(
                                    "Invalid SafeVarargs annotation. Constructor {} is not a varargs constructor.",
                                    c.name.name
                                ),
                            )
                            .with_help(
                                "remove `@SafeVarargs` or make the last parameter a varargs (`...`) parameter",
                            ),
                        );
                    }
                    self.push_scope();
                    for p in &c.params {
                        let mut p_ty =
                            self.resolve_header_type_ref(&p.ty, header_already_diagnosed);
                        self.check_raw_type_warning(&p.ty, &p_ty);
                        for _ in 0..p.extra_dims {
                            p_ty = Type::Array(Arc::new(p_ty));
                        }
                        if p.is_varargs {
                            if !has_safe_varargs && is_unchecked_cast_target(&p_ty) {
                                self.emit_lint_warning(
                                    "unchecked",
                                    p.name.span,
                                    format!(
                                        "Possible heap pollution from parameterized vararg type {p_ty}"
                                    ),
                                );
                            }
                            p_ty = Type::Array(Arc::new(p_ty));
                        }
                        self.declare_local(
                            &p.name.name,
                            p_ty,
                            p.modifiers.flags.contains(ModifierFlags::FINAL),
                            None,
                            p.name.span,
                        );
                    }
                    self.push_scope();
                    for (i, &stmt) in ctor_stmts.iter().enumerate() {
                        self.early = invocation.is_some_and(|idx| i <= idx);
                        self.check_stmt_id(stmt);
                    }
                    self.early = false;
                    self.pop_scope();
                    if let Some(span) = self.ctor_call.take()
                        && let Some(Resolution::Method(m)) =
                            self.sema.ctor_call_resolutions.get(&span)
                        && m.owner.as_str() == internal_name
                    {
                        delegates.insert(c.name.span, m.decl_span);
                    }
                    self.pop_scope();
                    self.tv_scope = saved_tv;
                    self.pop_decl_annotations(ann_state);
                }
                MemberDecl::CompactConstructor(cc) => {
                    self.in_static_context = false;
                    self.member_context = MemberContext::Method;
                    self.check_annotations_for_target(&cc.modifiers.annotations, "CONSTRUCTOR");
                    self.check_constructor_modifiers(&cc.modifiers);
                    let ann_state = self.push_decl_annotations(&cc.modifiers.annotations);
                    has_explicit_ctor = true;
                    self.return_type = Type::Void;
                    if let Some(cls) = self.table.get_class(internal_name) {
                        self.check_implicit_super_call(&cls, cc.name.span);
                    }
                    self.push_scope();
                    if let Some(cls) = self.table.get_class(internal_name) {
                        for rc in &cls.record_components {
                            self.declare_local(&rc.name, rc.ty.clone(), false, None, rc.span);
                        }
                    }
                    self.check_block(&cc.body);
                    self.pop_scope();
                    self.pop_decl_annotations(ann_state);
                }
                MemberDecl::Type(nested) => {
                    if restrict_statics
                        && (matches!(
                            nested,
                            TypeDecl::Interface(_)
                                | TypeDecl::Enum(_)
                                | TypeDecl::Annotation(_)
                                | TypeDecl::Record(_)
                        ) || nested
                            .modifiers()
                            .is_some_and(|m| m.flags.contains(ModifierFlags::STATIC)))
                    {
                        self.inner_static_error(nested.span());
                    }
                    self.check_type_decl(nested, &pkg, Some(internal_name));
                }
                MemberDecl::Empty(_) | MemberDecl::Error(_) => {}
            }
        }

        if !has_explicit_ctor && let Some(cls) = self.table.get_class(internal_name) {
            self.check_implicit_super_call(&cls, cls.name_span);
        }
        if saved_early {
            self.early_enclosing.pop();
        }
        self.early = saved_early;
        self.ctor_call = saved_call;
        let mut visited = AHashSet::new();
        for &start in delegates.keys() {
            let mut node = start;
            let mut chain = AHashSet::new();
            while let Some(&next) = delegates.get(&node) {
                if !chain.insert(node) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            node,
                            "recursive constructor invocation",
                        )
                        .with_help(
                            "break the `this(...)` delegation cycle so a constructor terminates by calling `super(...)`",
                        ),
                    );
                    break;
                }
                if !visited.insert(node) {
                    break;
                }
                node = next;
            }
        }

        self.enclosing_locals.truncate(prev_enclosing_len);
        self.field_initializer = prev_initializer;
        self.initializing_static = prev_kind;
        self.member_context = prev_member_ctx;
        self.invocation_switch = prev_inv_switch;
        self.switch_contexts = prev_switches;
        self.control_frames = prev_control;
        self.locals = prev_locals;
        self.scope_marks = prev_scope_marks;
        self.in_static_context = prev_static;
        self.return_type = prev_return;
        self.tv_scope = prev_tv;
        self.current_class = prev_class;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Validates all JPMS module directives (requires, exports, opens, uses, provides)"
    )]
    fn check_module_decl(&mut self, mdecl: &crate::ast::ModuleDecl) {
        let self_name = mdecl.name.to_dotted();
        let mut seen_requires: AHashSet<String> = AHashSet::new();
        let mut seen_exports: AHashSet<String> = AHashSet::new();
        let mut seen_opens: AHashSet<String> = AHashSet::new();
        let mut seen_uses: AHashSet<Symbol> = AHashSet::new();
        let mut seen_provides: AHashSet<Symbol> = AHashSet::new();

        for dir in &mdecl.directives {
            match dir {
                crate::ast::ModuleDirective::Requires {
                    is_static,
                    is_transitive,
                    module,
                    span,
                } => {
                    let target = module.to_dotted();
                    if *is_transitive
                        && target == "java.base"
                        && self.version < SourceVersion::Java25
                    {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::VERSION,
                            *span,
                            "requires transitive java.base is not supported before -source 25",
                        ));
                    }
                    if self_name == "java.base" {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                *span,
                                "requires directive not allowed in java.base",
                            )
                            .with_help("remove the `requires` directive; `java.base` cannot depend on other modules"),
                        );
                        continue;
                    }
                    if !seen_requires.insert(target.clone()) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                module.span,
                                format!("duplicate requires: {target}"),
                            )
                            .with_help(format!(
                                "remove the duplicate `requires {target};` directive"
                            )),
                        );
                        continue;
                    }
                    if *is_static && target == "java.base" {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                *span,
                                "modifier static not permitted on requires java.base",
                            )
                            .with_help("remove `static` from `requires java.base;` (or omit it, as `java.base` is required implicitly)"),
                        );
                    }
                    if target == self_name {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::CYCLE,
                                module.span,
                                format!("cyclic dependence involving {self_name}"),
                            )
                            .with_help("remove the self-referential `requires` directive"),
                        );
                        continue;
                    }
                    if !self.table.module_exists(&target) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                module.span,
                                format!("module not found: {target}"),
                            )
                            .with_help(
                                "verify the module name and ensure it is on `--module-path` or in the target JDK",
                            ),
                        );
                        continue;
                    }
                    // Check for transitive cycle back to `self_name`
                    let mut visited: AHashSet<String> = AHashSet::new();
                    let mut stack: Vec<(String, Vec<String>)> =
                        vec![(target.clone(), vec![self_name.clone(), target])];
                    while let Some((cur, path)) = stack.pop() {
                        if !visited.insert(cur.clone()) {
                            continue;
                        }
                        for dep in self.table.module_requires(&cur) {
                            if dep == self_name {
                                let mut full = path;
                                full.push(dep);
                                let chain = full.join(" -> ");
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::CYCLE,
                                        module.span,
                                        format!("cyclic dependence involving {self_name}"),
                                    )
                                    .with_note(format!("module cycle: {chain}"))
                                    .with_help(
                                        "break the circular `requires` dependency between these modules",
                                    ),
                                );
                                stack.clear();
                                break;
                            }
                            let mut next_path = path.clone();
                            next_path.push(dep.clone());
                            stack.push((dep, next_path));
                        }
                    }
                }
                crate::ast::ModuleDirective::Exports { package, to, .. } => {
                    let pkg = package.to_dotted();
                    if !self
                        .table
                        .module_has_package(&self_name, &package.to_internal())
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                package.span,
                                format!("package is empty or does not exist: {pkg}"),
                            )
                            .with_help(format!(
                                "add a source type in package `{pkg}` or remove `exports {pkg}`"
                            )),
                        );
                    }
                    if !seen_exports.insert(pkg.clone()) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                package.span,
                                format!("duplicate exports: {pkg}"),
                            )
                            .with_help(format!(
                                "combine or remove the duplicate `exports {pkg}` directive"
                            )),
                        );
                    }
                    let mut seen_to: AHashSet<String> = AHashSet::new();
                    for t in to {
                        let tname = t.to_dotted();
                        if !seen_to.insert(tname.clone()) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    t.span,
                                    format!("duplicate module in exports to: {tname}"),
                                )
                                .with_help(format!("remove the duplicate target module `{tname}`")),
                            );
                        }
                    }
                }
                crate::ast::ModuleDirective::Opens { package, to, span } => {
                    if mdecl.is_open {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                *span,
                                "opens directive not allowed in open module",
                            )
                            .with_help("remove `opens` (an `open module` already opens all packages) or remove `open` from the module"),
                        );
                    }
                    let pkg = package.to_dotted();
                    if !self.lint.none
                        && !self.lint.disabled.iter().any(|c| c == "opens")
                        && !self
                            .table
                            .module_has_package(&self_name, &package.to_internal())
                    {
                        self.diagnostics.push(Diagnostic::warning(
                            Some("opens"),
                            package.span,
                            format!("package is empty or does not exist: {pkg}"),
                        ));
                    }
                    if !seen_opens.insert(pkg.clone()) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                package.span,
                                format!("duplicate opens: {pkg}"),
                            )
                            .with_help(format!(
                                "combine or remove the duplicate `opens {pkg}` directive"
                            )),
                        );
                    }
                    let mut seen_to: AHashSet<String> = AHashSet::new();
                    for t in to {
                        let tname = t.to_dotted();
                        if !seen_to.insert(tname.clone()) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    t.span,
                                    format!("duplicate module in opens to: {tname}"),
                                )
                                .with_help(format!("remove the duplicate target module `{tname}`")),
                            );
                        }
                    }
                }
                crate::ast::ModuleDirective::Uses { service, .. } => {
                    if let Some(svc) = self.resolve_service(service, true)
                        && !seen_uses.insert(svc.internal_name)
                    {
                        let sname = service.to_dotted();
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                service.span,
                                format!("duplicate uses: {sname}"),
                            )
                            .with_help(format!("remove the duplicate `uses {sname}` directive")),
                        );
                    }
                }
                crate::ast::ModuleDirective::Provides { service, with, .. } => {
                    let service_cls = self.resolve_service(service, true);
                    if let Some(svc) = &service_cls
                        && !seen_provides.insert(svc.internal_name)
                    {
                        let sname = service.to_dotted();
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                service.span,
                                format!("duplicate provides: {sname}"),
                            )
                            .with_help(format!(
                                "combine multiple providers for `{sname}` into a single `provides ... with ...` directive"
                            )),
                        );
                    }
                    let mut seen_impls: AHashSet<Symbol> = AHashSet::new();
                    for provider in with {
                        let Some(implementation) = self.resolve_service(provider, false) else {
                            continue;
                        };
                        if !seen_impls.insert(implementation.internal_name) {
                            let pname = provider.to_dotted();
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    provider.span,
                                    format!("duplicate provides: {pname}"),
                                )
                                .with_help(format!(
                                    "remove the duplicate provider `{pname}` from the `with` clause"
                                )),
                            );
                            continue;
                        }
                        let Some(service) = &service_cls else {
                            continue;
                        };
                        let factory = implementation.methods.iter().find(|m| {
                            m.name == "provider"
                                && m.is_static()
                                && m.is_public()
                                && m.params.is_empty()
                        });
                        let valid = if let Some(method) = factory {
                            is_subtype(
                                self.table,
                                &method.return_type,
                                &Type::class_sym(service.internal_name),
                            )
                        } else {
                            !implementation.is_abstract()
                                && !implementation.is_inner_class()
                                && implementation.methods.iter().any(|m| {
                                    m.is_constructor() && m.params.is_empty() && m.is_public()
                                })
                                && is_erased_subtype(
                                    self.table,
                                    implementation.internal_name,
                                    service.internal_name,
                                )
                        };
                        let provider_module = self
                            .table
                            .file_modules
                            .get(&implementation.file_id)
                            .or(implementation.module_name.as_ref());
                        if provider_module != self.table.file_modules.get(&self.file_id) || !valid {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    provider.span,
                                    "invalid service provider",
                                )
                                .with_help(
                                    "a service provider must be in this module and either implement the service with a public no-arg constructor or declare `public static <Service> provider()`",
                                ),
                            );
                        }
                    }
                }
            }
        }

        // JLS §7.4.3: JPMS split-package validation across all read modules.
        let read_modules = self.table.module_read_set(&self_name);
        let mut pkg_provider: AHashMap<String, String> = AHashMap::new();
        for dep in read_modules {
            for pkg in self.table.module_exports_to(&dep, &self_name) {
                let pkg_dotted = pkg.replace('/', ".");
                if self.table.module_has_package(&self_name, &pkg) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            mdecl.name.span,
                            format!(
                                "package {pkg_dotted} exists in another module: {dep}"
                            ),
                        )
                        .with_help(format!(
                            "rename package `{pkg_dotted}` in `{self_name}` or remove the conflicting `requires` dependency on `{dep}`"
                        )),
                    );
                } else if let Some(prev_mod) = pkg_provider.get(&pkg)
                    && prev_mod != &dep
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            mdecl.name.span,
                            format!(
                                "module {self_name} reads package {pkg_dotted} from both {prev_mod} and {dep}"
                            ),
                        )
                        .with_help(format!(
                            "eliminate the split package `{pkg_dotted}` shared by `{prev_mod}` and `{dep}`"
                        )),
                    );
                } else {
                    pkg_provider.insert(pkg, dep.clone());
                }
            }
        }
    }

    fn resolve_service(
        &mut self,
        name: &crate::ast::QualifiedName,
        is_service: bool,
    ) -> Option<Arc<ClassSymbol>> {
        let parts: Vec<_> = name.parts.iter().map(|p| p.name.as_str()).collect();
        let cls = crate::sema::enter::resolve_type_name(&parts, "", self.file_id, self.table)
            .and_then(|n| self.table.get_class(&n));
        if let Some(c) = cls
            && c.access_flags & 1 != 0
            && self.table.module_accessible(self.file_id, &c.internal_name)
        {
            if is_service && c.kind == ClassKind::Enum {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::MODIFIER,
                    name.span,
                    format!("the service definition is an enum: {}", name.to_dotted()),
                ));
                return None;
            }
            self.sema.module_types.insert(name.span, c.internal_name);
            return Some(c);
        }
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::UNRESOLVED,
                name.span,
                format!("cannot resolve service type {}", name.to_dotted()),
            )
            .with_help(if is_service {
                "verify the service type is `public`, non-`enum`, and accessible to this module"
            } else {
                "verify the service provider type is `public` and accessible to this module"
            }),
        );
        None
    }

    fn inner_static_error(&mut self, span: Span) {
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::VERSION,
                span,
                "static declarations in inner classes require source 16 or higher",
            )
            .with_help("only constant variables may be static here before Java 16"),
        );
    }

    fn check_method_declaration(&mut self, m: &crate::ast::MethodDecl) {
        let Some(owner) = self.table.get_class(&self.current_class) else {
            return;
        };
        let flags = m.modifiers.flags;
        let interface = owner.is_interface();
        let is_static = flags.contains(ModifierFlags::STATIC);
        let private = flags.contains(ModifierFlags::PRIVATE);
        if interface && private && self.version < SourceVersion::Java9 {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::VERSION,
                    m.name.span,
                    "private interface methods require source 9 or higher",
                )
                .with_help("compile with --release 9 or higher"),
            );
        }
        let default = flags.contains(ModifierFlags::DEFAULT);
        if interface && (is_static || default) && !self.version.supports_lambdas() {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::VERSION,
                    m.name.span,
                    "static and default interface methods require source 8 or higher",
                )
                .with_help("compile with -source 8 or higher"),
            );
        }
        let native = flags.contains(ModifierFlags::NATIVE);
        let abstract_method = flags.contains(ModifierFlags::ABSTRACT)
            || (interface && !is_static && !private && !default);
        let access_mask =
            ModifierFlags::PUBLIC.0 | ModifierFlags::PROTECTED.0 | ModifierFlags::PRIVATE.0;
        let multiple_access = (flags.0 & access_mask).count_ones() > 1;
        let incompatible = multiple_access
            || abstract_method
                && (is_static
                    || private
                    || default
                    || native
                    || flags.contains(ModifierFlags::FINAL)
                    || flags.contains(ModifierFlags::SYNCHRONIZED)
                    || flags.contains(ModifierFlags::STRICTFP))
            || interface
                && (native
                    || flags.contains(ModifierFlags::FINAL)
                    || flags.contains(ModifierFlags::SYNCHRONIZED)
                    || flags.contains(ModifierFlags::PROTECTED))
            || default && (!interface || private || is_static)
            || native && flags.contains(ModifierFlags::STRICTFP)
            || flags.contains(ModifierFlags::TRANSIENT)
            || flags.contains(ModifierFlags::VOLATILE)
            || flags.contains(ModifierFlags::SEALED)
            || flags.contains(ModifierFlags::NON_SEALED);
        let message = if incompatible {
            "illegal combination of method modifiers"
        } else if m.body.is_some() && abstract_method {
            "abstract methods cannot have a body"
        } else if m.body.is_some() && native {
            "native methods cannot have a body"
        } else if m.body.is_none() && !abstract_method && !native {
            "missing method body, or declare abstract"
        } else if abstract_method
            && !interface
            && !owner.is_abstract()
            && owner.kind != ClassKind::Enum
        {
            "abstract method in a non-abstract class"
        } else {
            return;
        };
        let help = if message.contains("abstract method in a non-abstract class") {
            "declare the enclosing class `abstract` or provide a method body `{ ... }`"
        } else {
            "adjust the method modifiers or body to satisfy Java method declaration rules"
        };
        self.diagnostics.push(
            Diagnostic::error(DiagnosticCode::MODIFIER, m.name.span, message).with_help(help),
        );
    }

    fn check_method_safe_varargs(&mut self, m: &crate::ast::MethodDecl) {
        let is_varargs = m.params.last().is_some_and(|p| p.is_varargs);
        let has_safe_varargs = self.has_safe_varargs_annotation(&m.modifiers.annotations);
        if has_safe_varargs {
            let flags = m.modifiers.flags;
            let is_static = flags.contains(ModifierFlags::STATIC);
            let is_final = flags.contains(ModifierFlags::FINAL);
            let is_private = flags.contains(ModifierFlags::PRIVATE);
            if !is_varargs {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::MODIFIER,
                        m.name.span,
                        format!(
                            "Invalid SafeVarargs annotation. Method {} is not a varargs method.",
                            m.name.name
                        ),
                    )
                    .with_help(
                        "remove `@SafeVarargs` or make the last parameter a varargs (`...`) parameter",
                    ),
                );
            } else if !(is_static || is_final || (is_private && self.version.feature() >= 9)) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::MODIFIER,
                        m.name.span,
                        format!(
                            "Invalid SafeVarargs annotation. Instance method {} is not final.",
                            m.name.name
                        ),
                    )
                    .with_help(
                        "mark the method `final`, `static`, or `private` (Java 9+), or remove `@SafeVarargs`",
                    ),
                );
            }
        } else if is_varargs
            && self.is_lint_active("unchecked")
            && let Some(owner) = self.table.get_class(&self.current_class)
            && let Some(msym) = owner.methods.iter().find(|ms| ms.span == m.name.span)
            && let Some(Type::Array(elem)) = msym.params.last()
            && is_unchecked_cast_target(elem)
            && let Some(last_p) = m.params.last()
        {
            self.emit_lint_warning(
                "unchecked",
                last_p.name.span,
                format!("Possible heap pollution from parameterized vararg type {elem}"),
            );
        }
    }

    // A symbolic method reference must name a class accessible to the caller, even if
    // the public method was inherited from a package-private or unexported class.
    fn accessible_method_owner(
        &self,
        declaring: Symbol,
        qualifier: Symbol,
    ) -> Option<Arc<ClassSymbol>> {
        if declaring == qualifier {
            return None;
        }
        let decl = self.table.get_class_sym(declaring)?;
        if self.is_member_accessible(&declaring, decl.access_flags, false)
            && self.table.module_accessible(self.file_id, &declaring)
        {
            return None;
        }
        self.table.get_class_sym(qualifier)
    }

    // JLS 13.1 requires the qualifying type in a symbolic reference, even
    // when the declaring type is accessible. Accessor planning still needs
    // the protected declaration, and an inaccessible qualifier cannot be named.
    fn symbolic_owner(
        &self,
        declaring: Symbol,
        qualifier: Symbol,
        is_protected: impl FnOnce() -> bool,
    ) -> Symbol {
        if declaring == qualifier {
            return declaring;
        }
        let may_need_accessor = qualifier != self.current_class
            && self.current_class.contains('$')
            && self.current_class.rsplit_once('/').map_or("", |(p, _)| p)
                != declaring.rsplit_once('/').map_or("", |(p, _)| p)
            && is_protected();
        if !may_need_accessor
            && let Some(cls) = self.table.get_class_sym(qualifier)
            && self.is_member_accessible(&qualifier, cls.access_flags, false)
            && self.table.module_accessible(self.file_id, &qualifier)
            && is_erased_subtype(self.table, qualifier, declaring)
        {
            return qualifier;
        }
        self.accessible_method_owner(declaring, qualifier)
            .map_or(declaring, |c| c.internal_name)
    }

    fn qualify_method(&self, res: &mut Resolution, qualifier: Symbol) {
        if let Resolution::Method(m) = res
            && !m.is_private
            && m.owner != qualifier
        {
            let owner = self.symbolic_owner(m.owner, qualifier, || {
                self.table.get_class_sym(m.owner).is_some_and(|cls| {
                    let matches = |method: &crate::sema::env::MethodSymbol| {
                        method.name == m.name
                            && method.descriptor == m.descriptor
                            && method.is_protected()
                    };
                    cls.method_indices_by_name(m.name).map_or_else(
                        || cls.methods.iter().any(matches),
                        |indices| {
                            indices
                                .iter()
                                .any(|&i| cls.methods.get(i as usize).is_some_and(matches))
                        },
                    )
                })
            });
            if owner != m.owner
                && let Some(cls) = self.table.get_class_sym(owner)
            {
                let m = Arc::make_mut(m);
                m.owner = owner;
                m.owner_is_interface = cls.is_interface();
            }
        }
    }

    fn check_header_annotations(&mut self, decl: &TypeDecl) {
        let (params, interfaces) = match decl {
            TypeDecl::Class(c) => {
                if let Some(base) = &c.extends {
                    self.check_type_annotations(base);
                }
                (c.type_params.as_slice(), &c.implements)
            }
            TypeDecl::Interface(i) => (i.type_params.as_slice(), &i.extends),
            TypeDecl::Enum(e) => (&[][..], &e.implements),
            TypeDecl::Record(r) => {
                for component in &r.components {
                    let (leading, ellipsis) = component.annotation_sites();
                    self.check_typed_annotations(leading, "RECORD_COMPONENT", &component.ty, 0);
                    self.check_annotations_for_target(ellipsis, "TYPE_USE");
                    self.check_type_annotations(&component.ty);
                }
                (r.type_params.as_slice(), &r.implements)
            }
            TypeDecl::Annotation(_) | TypeDecl::Error(_) => return,
        };
        self.check_type_parameters(params);
        for interface in interfaces {
            self.check_type_annotations(interface);
        }
    }

    fn check_type_parameters(&mut self, params: &[crate::ast::TypeParam]) {
        for param in params {
            self.check_annotations_for_target(&param.annotations, "TYPE_PARAMETER");
            for bound in &param.bounds {
                self.check_type_annotations(bound);
            }
        }
    }

    fn check_typed_annotations(
        &mut self,
        annotations: &[crate::ast::Annotation],
        site: &str,
        ty: &TypeRef,
        index: usize,
    ) {
        let declaration_site = if site == "METHOD" && matches!(ty, TypeRef::Void(_)) {
            "void method"
        } else if matches!(ty, TypeRef::Var(_)) {
            match site {
                "LOCAL_VARIABLE" => "var local",
                "PARAMETER" => "var parameter",
                _ => site,
            }
        } else {
            site
        };
        self.check_annotations_for_target(annotations, declaration_site);
        if annotations.is_empty() {
            return;
        }
        let mut reported = AHashSet::new();
        self.check_typed_annotation_scoping(annotations, site, ty, index, &mut reported);
    }

    fn check_typed_annotation_scoping(
        &mut self,
        annotations: &[crate::ast::Annotation],
        site: &str,
        mut ty: &TypeRef,
        index: usize,
        reported: &mut AHashSet<Span>,
    ) {
        if let TypeRef::Union(alts, _) = ty {
            for alt in alts {
                self.check_typed_annotation_scoping(annotations, site, alt, index, reported);
            }
            return;
        }
        while let TypeRef::Array { element, .. } = ty {
            ty = element;
        }
        let TypeRef::Named { segments, .. } = ty else {
            return;
        };
        if index + 1 >= segments.len() {
            return;
        }

        // JLS 9.7.4. A qualifier denotes an enclosing type only when the
        // selected members are all non-static inner classes. A package or
        // the qualifier of a static member has no type to annotate.
        let names: Vec<_> = segments.iter().map(|seg| seg.name.name.as_str()).collect();
        let mut current = crate::sema::enter::resolve_type_name(
            &names,
            &self.current_class,
            self.file_id,
            self.table,
        )
        .and_then(|name| self.table.get_class(&name));
        for _ in index + 1..segments.len() {
            let Some(cls) = current else { return };
            if cls.is_inner_class() {
                current = cls
                    .enclosing_class
                    .and_then(|owner| self.table.get_class_sym(owner));
                continue;
            }
            for ann in annotations {
                if site != "TYPE_USE" {
                    let parts: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
                    let applies_only_to_type = crate::sema::enter::resolve_type_name(
                        &parts,
                        &self.current_class,
                        self.file_id,
                        self.table,
                    )
                    .and_then(|name| self.table.get_class(&name))
                    .and_then(|c| c.annotation_targets.clone())
                    .is_some_and(|ts| {
                        let applies_to_decl = if site == "RECORD_COMPONENT" {
                            ts.iter().any(|t| {
                                matches!(
                                    t.as_str(),
                                    "RECORD_COMPONENT" | "FIELD" | "METHOD" | "PARAMETER"
                                )
                            })
                        } else {
                            ts.iter().any(|t| t == site)
                        };
                        ts.iter().any(|t| t == "TYPE_USE") && !applies_to_decl
                    });
                    if !applies_only_to_type {
                        continue;
                    }
                }
                if reported.insert(ann.span) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        ann.span,
                        "scoping construct cannot be annotated with type-use annotation",
                    ));
                }
            }
            return;
        }
    }

    // Check annotations on the syntactic type before resolving it. Resolution
    // erases locations such as individual dimensions and qualified segments.
    fn check_type_annotations(&mut self, ty: &TypeRef) {
        use crate::ast::WildcardBound;
        match ty {
            TypeRef::Named { segments, .. } => {
                for (index, segment) in segments.iter().enumerate() {
                    self.check_typed_annotations(&segment.annotations, "TYPE_USE", ty, index);
                    if let Some(args) = &segment.type_args {
                        for arg in args {
                            self.check_type_annotations(arg);
                        }
                    }
                }
            }
            TypeRef::Array {
                element,
                annotations,
                ..
            } => {
                self.check_annotations_for_target(annotations, "TYPE_USE");
                self.check_type_annotations(element);
            }
            TypeRef::Primitive { annotations, .. } => {
                self.check_annotations_for_target(annotations, "TYPE_USE");
            }
            TypeRef::Wildcard {
                annotations, bound, ..
            } => {
                self.check_annotations_for_target(annotations, "TYPE_USE");
                if let Some(WildcardBound::Extends(t) | WildcardBound::Super(t)) = bound {
                    self.check_type_annotations(t);
                }
            }
            TypeRef::Intersection(types, _) | TypeRef::Union(types, _) => {
                for t in types {
                    self.check_type_annotations(t);
                }
            }
            TypeRef::Void(_) | TypeRef::Error(_) | TypeRef::Var(_) => {}
        }
    }

    fn check_constructor_modifiers(&mut self, mods: &crate::ast::Modifiers) {
        let access =
            ModifierFlags::PUBLIC.0 | ModifierFlags::PROTECTED.0 | ModifierFlags::PRIVATE.0;
        if mods.flags.0 & !access != 0 || mods.flags.0.count_ones() > 1 {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::MODIFIER,
                    mods.span,
                    "illegal constructor modifiers",
                )
                .with_help("a constructor may have at most one access modifier"),
            );
        }
    }

    fn check_formals(
        &mut self,
        receiver: Option<&crate::ast::ReceiverParam>,
        params: &[crate::ast::Param],
        constructor: bool,
    ) {
        if let Some(receiver) = receiver {
            let actual = self.resolve_local_or_type_ref(&receiver.ty);
            if !constructor && self.in_static_context {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::MODIFIER,
                        receiver.span,
                        "receiver parameter not allowed in static method",
                    )
                    .with_help("remove the `this` receiver parameter from this `static` method"),
                );
            } else {
                let expected = self.table.get_class(&self.current_class).and_then(|cls| {
                    if constructor {
                        if !cls.needs_outer_this() {
                            return None;
                        }
                        self.table.get_class_sym(cls.enclosing_class?)
                    } else {
                        Some(cls)
                    }
                });
                if !actual.is_error()
                    && !expected.is_some_and(|cls| {
                        let qualifier = constructor.then_some(cls.simple_name);
                        receiver.qualifier.as_ref().map(|q| q.name) == qualifier
                            && actual
                                == Type::Class(default_class_type_with_owner(self.table, &cls))
                    })
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            receiver.span,
                            "receiver parameter does not match the enclosing class",
                        )
                        .with_help(if constructor {
                            "use the immediately enclosing instance as Outer Outer.this in an inner constructor"
                        } else {
                            "use the declaring class type followed by this"
                        }),
                    );
                }
            }
        }
        for p in params {
            if p.modifiers.flags.0 & !ModifierFlags::FINAL.0 != 0 {
                self.diagnostics.push(
                    Diagnostic::error(DiagnosticCode::MODIFIER, p.modifiers.span, "illegal parameter modifier")
                        .with_help("only annotations and the `final` modifier are permitted on formal parameters"),
                );
            }
            self.check_typed_annotations(&p.modifiers.annotations, "PARAMETER", &p.ty, 0);
            self.check_annotations_for_target(&p.varargs_annotations, "TYPE_USE");
        }
    }

    fn check_annotations_for_target(&mut self, anns: &[crate::ast::Annotation], target_site: &str) {
        if anns.is_empty() {
            return;
        }
        let mut counts: AHashMap<String, (usize, Span)> = AHashMap::new();
        for ann in anns {
            self.check_annotation_at(ann, None, target_site);
            if anns.len() > 1 {
                let parts: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
                if let Some(name) = crate::sema::enter::resolve_type_name(
                    &parts,
                    &self.current_class,
                    self.file_id,
                    self.table,
                ) {
                    let entry = counts.entry(name.clone()).or_insert((0, ann.span));
                    entry.0 += 1;
                    if entry.0 == 2
                        && self
                            .table
                            .get_class(&name)
                            .is_none_or(|c| c.repeatable_container.is_none())
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                ann.span,
                                "duplicate non-repeatable annotation",
                            )
                            .with_help(
                                "remove the duplicate annotation or mark its declaration with `@Repeatable`",
                            ),
                        );
                    }
                }
            }
        }
        // JLS §9.7.5: reject coexistence of repeated `@A @A` and its container `@Container(...)`.
        if counts.len() > 1 {
            for (name, &(count, span)) in &counts {
                if count > 1
                    && let Some(container) = self
                        .table
                        .get_class(name)
                        .and_then(|c| c.repeatable_container.clone())
                    && counts.contains_key(&container)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            span,
                            format!(
                                "cannot use both repeatable annotation {} and its container {}",
                                name.replace(['/', '$'], "."),
                                container.replace(['/', '$'], ".")
                            ),
                        )
                        .with_help(
                            "either repeat the annotation directly or wrap all occurrences inside its container annotation, not both",
                        ),
                    );
                }
            }
        }
    }

    fn check_annotation(&mut self, ann: &crate::ast::Annotation, expected: Option<&Type>) {
        self.check_annotation_at(ann, expected, "");
    }

    fn check_annotation_at(
        &mut self,
        ann: &crate::ast::Annotation,
        expected: Option<&Type>,
        target_site: &str,
    ) {
        let segments: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
        if segments.contains(&"<error>") {
            return;
        }
        let Some(cls) = crate::sema::enter::resolve_type_name(
            &segments,
            &self.current_class,
            self.file_id,
            self.table,
        )
        .and_then(|name| self.table.get_class(&name)) else {
            if self.suppress_suggestions > 0 {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::UNRESOLVED_TYPE,
                    ann.span,
                    "cannot find symbol",
                ));
                return;
            }
            let (help, suggs) = crate::sema::enter::suggest_unresolved_type_infos(
                &segments,
                ann.name.span,
                &self.current_class,
                self.file_id,
                self.table,
            );
            let dotted = ann.name.to_dotted();
            let qualifier = segments
                .split_last()
                .filter(|(_, init)| !init.is_empty())
                .map(|(_, init)| init.join("."));
            let mut diag = Diagnostic::error(
                DiagnosticCode::UNRESOLVED_TYPE,
                ann.span,
                format!("cannot find symbol: class {dotted}"),
            )
            .with_detail_info(crate::diagnostic::DiagnosticDetail::UnresolvedType {
                name: dotted,
                qualifier,
            })
            .with_help(help);
            for s in suggs {
                diag = diag.with_suggestion(s);
            }
            self.diagnostics.push(diag);
            return;
        };
        if cls.kind != ClassKind::Annotation
            || expected.is_some_and(|t| t.internal_symbol() != cls.internal_name)
            || !self.is_member_accessible(
                cls.enclosing_class.as_deref().unwrap_or(&cls.internal_name),
                cls.access_flags,
                false,
            )
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    ann.span,
                    "accessible annotation type required",
                )
                .with_help("ensure the referenced type is an accessible `@interface` annotation"),
            );
            return;
        }
        if self.table.track_type_uses
            && cls.is_source
            && let Some(last) = ann.name.parts.last()
        {
            self.table.record_type_use(last.span, cls.name_span);
        }
        if !target_site.is_empty()
            && cls
                .annotation_targets
                .as_deref()
                .map_or(target_site == "TYPE_USE", |targets| {
                    !annotation_target_allowed(targets, target_site)
                })
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    ann.span,
                    "annotation interface not applicable to this kind of declaration",
                )
                .with_help(if cls.annotation_targets.is_none() {
                    format!(
                        "`@{}` needs `@Target(ElementType.TYPE_USE)` for this type context",
                        cls.simple_name
                    )
                } else {
                    format!(
                        "`@{}` is restricted by `@Target` and cannot be applied to `{target_site}`",
                        cls.simple_name
                    )
                }),
            );
        }
        self.check_annotation_arguments(ann, &cls);
    }

    fn check_annotation_arguments(&mut self, ann: &crate::ast::Annotation, cls: &ClassSymbol) {
        let mut seen = AHashSet::new();
        for arg in &ann.args {
            let name = arg.name.as_ref().map_or("value", |id| id.name.as_str());
            if let Some(m) = cls.methods.iter().find(|m| m.name == name)
                && seen.insert(m.name)
            {
                self.check_annotation_value(&arg.value, &m.return_type);
            } else {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        arg.span,
                        format!("invalid or duplicate annotation element: {name}"),
                    )
                    .with_help(
                        "check the annotation's declared elements and pass each element at most once",
                    ),
                );
            }
        }
        for m in &cls.methods {
            if m.is_abstract() && !m.has_default_value && !seen.contains(&m.name) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        ann.span,
                        format!("missing value for annotation element {}", m.name),
                    )
                    .with_help(format!(
                        "provide `{} = ...` in the annotation arguments",
                        m.name
                    )),
                );
            }
        }
    }

    fn check_annotation_value(&mut self, val: &crate::ast::AnnotationValue, expected: &Type) {
        let elem = if let Type::Array(t) = expected {
            t.as_ref()
        } else {
            expected
        };
        match val {
            crate::ast::AnnotationValue::Expr(e) => {
                let actual = self.check_expr(*e, Some(elem));
                self.check_assignable(elem, &actual, *e);
                let stripped_e = strip_parens(self.arena, *e);
                let enum_constant = matches!(
                    self.sema.get_resolution(stripped_e),
                    Some(Resolution::Field { owner, name, .. })
                        if self
                            .table
                            .get_class_sym(self.sema.field_declaration_owner(stripped_e, *owner))
                            .is_some_and(|c| c.enum_constants.iter().any(|n| n == name.as_str()))
                );
                if !actual.is_error()
                    && self.sema.get_const(*e).is_none()
                    && !enum_constant
                    && !matches!(self.arena.expr(*e).kind, ExprKind::ClassLiteral(_))
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(*e),
                            "invalid annotation element value",
                        )
                        .with_help(
                            "annotation element values must be compile-time constants, enum constants, or class literals",
                        ),
                    );
                }
            }
            crate::ast::AnnotationValue::Array(items, span) => {
                if !matches!(expected, Type::Array(_)) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            *span,
                            "array initializer not allowed here",
                        )
                        .with_help("provide a single value rather than `{ ... }` for a non-array annotation element"),
                    );
                }
                for item in items {
                    self.check_annotation_value(item, elem);
                }
            }
            crate::ast::AnnotationValue::Annotation(nested) => {
                self.check_annotation(nested, Some(elem));
            }
        }
    }

    fn check_implicit_super_call(&mut self, cls: &ClassSymbol, ctor_span: Span) {
        if cls.internal_name == Symbol::OBJECT
            || cls.is_interface()
            || cls.kind == ClassKind::Enum
            || cls.simple_name.is_empty()
        {
            return;
        }
        let super_ct = match cls.super_class.as_ref() {
            Some(Type::Class(ct)) => ct.clone(),
            Some(Type::Error) => return,
            _ => ClassType::simple("java/lang/Object"),
        };
        let Some(sc) = self.table.get_class_sym(super_ct.internal_name) else {
            return;
        };
        // Avoid cascading constructor diagnostics when Phase 3 already rejected the superclass
        // (e.g., extending an interface, final class, enum, java.lang.Enum, or record).
        if sc.is_interface()
            || sc.is_final()
            || sc.kind == ClassKind::Enum
            || sc.kind == ClassKind::Record
            || sc.internal_name.as_str() == "java/lang/Enum"
            || (cls.kind != ClassKind::Record && sc.internal_name.as_str() == "java/lang/Record")
        {
            return;
        }
        if !self.check_super_enclosing(cls, &super_ct, &sc, None, ctor_span) {
            return;
        }
        if let Some((res, _)) =
            self.resolve_call_ext(&super_ct, "<init>", &[], &[], None, ctor_span, true, true)
        {
            let throws = std::mem::take(&mut self.last_call_throws);
            if !throws.is_empty() {
                self.sema
                    .implicit_super_throws
                    .insert((cls.internal_name, ctor_span), throws);
            }
            self.sema
                .implicit_super_resolutions
                .insert((cls.internal_name, ctor_span), res);
        }
    }

    fn check_super_enclosing(
        &mut self,
        cls: &ClassSymbol,
        super_ct: &ClassType,
        sc: &ClassSymbol,
        qualifier: Option<ExprId>,
        ctor_span: Span,
    ) -> bool {
        if let Some(q) = qualifier {
            let actual = self.check_expr(q, None);
            let Some(owner) = sc.enclosing_class.filter(|_| sc.needs_outer_this()) else {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    self.arena.expr_span(q),
                    "illegal qualifier for non-inner superclass",
                ));
                return false;
            };
            let required = super_ct
                .owner
                .as_deref()
                .map_or_else(|| Type::class_sym(owner), |ct| Type::Class(ct.clone()));
            if !actual.is_error()
                && (!actual.is_reference()
                    || matches!(actual, Type::Null)
                    || !is_subtype_unchecked(self.table, &actual, &required))
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    self.arena.expr_span(q),
                    format!("incompatible types: {actual} cannot be converted to {required}"),
                ));
                return false;
            }
            return true;
        }
        if sc.needs_outer_this()
            && let Some(sc_enc) = sc.enclosing_class
        {
            let mut has_enclosing_inst = false;
            let mut cur_opt = Some(cls.internal_name);
            while let Some(cur_sym) = cur_opt {
                if cur_sym != cls.internal_name
                    && !self.early_enclosing.contains(&cur_sym)
                    && is_erased_subtype(self.table, cur_sym, sc_enc)
                {
                    has_enclosing_inst = true;
                    break;
                }
                if let Some(c) = self.table.get_class_sym(cur_sym)
                    && c.needs_outer_this()
                {
                    cur_opt = c.enclosing_class;
                } else {
                    break;
                }
            }
            if !has_enclosing_inst {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::ACCESS,
                        ctor_span,
                        format!(
                            "an enclosing instance that contains {} is required",
                            super_ct.internal_name.replace('/', ".")
                        ),
                    )
                    .with_help(
                        "call `outer.super(...)` with an enclosing instance, or declare the inner superclass `static`",
                    ),
                );
                return false;
            }
        }
        true
    }

    fn next_anon_index(&mut self, enclosing: &str) -> u32 {
        let counter = self.anon_counters.entry(enclosing.to_string()).or_insert(0);
        *counter += 1;
        *counter
    }

    fn check_block(&mut self, block: &Block) {
        let saved_inv_switch = self.invocation_switch.take();
        self.push_scope();
        for &stmt in self.arena.stmt_list(block.stmts) {
            self.check_stmt_id(stmt);
        }
        self.pop_scope();
        self.invocation_switch = saved_inv_switch;
    }

    fn check_stmt_id(&mut self, stmt_id: StmtId) {
        let stmt = self.arena.stmt(stmt_id);
        self.check_stmt(stmt);
    }

    fn check_local_annotations(&mut self, decl: &LocalVarDecl) {
        let annotations = &decl.modifiers.annotations;
        self.check_typed_annotations(annotations, "LOCAL_VARIABLE", &decl.ty, 0);
    }

    fn infer_local_type(&mut self, init: ExprId, span: Span) -> Type {
        let saved_inv_switch = self.invocation_switch.take();
        self.initializing_vars.push(span);
        let inferred = self.check_expr(init, None);
        let _ = self.initializing_vars.pop();
        self.invocation_switch = saved_inv_switch;
        if matches!(inferred, Type::Null | Type::Void) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    span,
                    "cannot infer type for local variable initialized to null or void",
                )
                .with_help("specify an explicit type instead of `var` (e.g., `String x = null;`)"),
            );
            Type::Error
        } else {
            upward_project_captures(&inferred)
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checks local variable annotations, var inference, extra array dimensions, and duplicate bindings"
    )]
    fn check_local_var(&mut self, decl: &LocalVarDecl) {
        self.check_local_annotations(decl);
        let is_var = matches!(decl.ty, TypeRef::Var(_));
        let is_final = decl.modifiers.flags.contains(ModifierFlags::FINAL);
        let declared_ty = if is_var {
            Type::Error
        } else if !self.version.supports_var()
            && matches!(&decl.ty, TypeRef::Named {segments, ..} if matches!(segments.as_slice(), [s] if s.name.name == "var" && s.type_args.is_none()))
            && self.lookup_local_type("var").is_none()
            && !self.tv_scope.contains_key(&Symbol::intern("var"))
            && matches!(
                crate::sema::enter::resolve_type_name_checked(
                    &["var"],
                    &self.current_class,
                    self.file_id,
                    self.table
                ),
                crate::sema::enter::TypeNameResolution::NotFound
            )
        {
            // Keep the version hint only when no pre-10 type named var is in scope.
            self.diagnostics.push(Diagnostic::error(DiagnosticCode::VERSION, decl.ty.span(),
                format!("local variable type inference ('var') not supported in -source {} (use -source 10 or higher)", self.version))
                .with_help("compile with `--release 10` or `-source 10` (or higher)"));
            Type::Error
        } else {
            let t = self.resolve_local_or_type_ref(&decl.ty);
            self.check_raw_type_warning(&decl.ty, &t);
            t
        };
        let base_array_depth = type_ref_array_depth(&decl.ty);
        for var_decl in &decl.declarators {
            // JLS 6.3 includes the initializer in the declarator's scope.
            let mut local_ty = declared_ty.clone();
            if let Some(ann_ty) = var_decl.annotated_ty.as_deref() {
                let extra = type_ref_array_depth(ann_ty).saturating_sub(base_array_depth);
                let mut cur = ann_ty;
                for _ in 0..extra {
                    if let TypeRef::Array {
                        element,
                        annotations,
                        ..
                    } = cur
                    {
                        self.check_annotations_for_target(annotations, "TYPE_USE");
                        local_ty = Type::Array(Arc::new(local_ty));
                        cur = element;
                    }
                }
            } else {
                for _ in 0..var_decl.extra_dims {
                    local_ty = Type::Array(Arc::new(local_ty));
                }
            }
            self.declare_local_ex(
                &var_decl.name.name,
                local_ty.clone(),
                is_final,
                is_final && var_decl.init.is_none(),
                None,
                var_decl.name.span,
            );
            let ty = if is_var {
                if let Some(init) = var_decl.init {
                    self.infer_local_type(init, var_decl.name.span)
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            var_decl.name.span,
                            "cannot use 'var' on variable without initializer",
                        )
                        .with_help(
                            "add an initializer expression (`var x = ...;`) or declare an explicit type",
                        ),
                    );
                    Type::Error
                }
            } else {
                if let Some(init) = var_decl.init {
                    let saved_inv_switch = self.invocation_switch.take();
                    let init_ty = self.check_expr(init, Some(&local_ty));
                    self.invocation_switch = saved_inv_switch;
                    self.check_assignable(&local_ty, &init_ty, init);
                }
                local_ty
            };
            let const_val = if is_final
                && (ty.is_primitive() || ty.is_string())
                && let Some(init) = var_decl.init
            {
                self.sema
                    .get_const(init)
                    .and_then(|v| v.for_declaration(&ty))
            } else {
                None
            };
            if is_var {
                self.sema
                    .set_local_decl_type(var_decl.name.span, ty.clone());
            }
            if let Some(local) = self
                .locals
                .iter_mut()
                .rev()
                .find(|v| v.decl_span == var_decl.name.span)
            {
                local.const_val = const_val;
                if is_var {
                    local.ty = ty;
                }
            }
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        crate::grow_stack(|| self.check_stmt_inner(stmt));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "full Java statement checking dispatch"
    )]
    fn check_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Block(b) => self.check_block(b),
            Stmt::Empty(_) | Stmt::Error(_) => {}
            Stmt::Break { label, span } => {
                if let Some(lbl) = label {
                    if let Some(index) = self.control_frames.iter().rposition(
                        |f| matches!(f, ControlFrame::Label { name, .. } if name == &lbl.name),
                    ) {
                        if let Some(&ControlFrame::Label { span, is_loop, .. }) =
                            self.control_frames.get(index)
                        {
                            self.break_targets.insert(span);
                            if is_loop {
                                let mut next = index + 1;
                                while matches!(
                                    self.control_frames.get(next),
                                    Some(ControlFrame::Label { .. })
                                ) {
                                    next += 1;
                                }
                                if let Some(ControlFrame::Loop { span }) =
                                    self.control_frames.get(next)
                                {
                                    self.break_targets.insert(*span);
                                }
                            }
                        }
                    } else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                lbl.span,
                                format!("undefined label: {}", lbl.name),
                            )
                            .with_help(format!(
                                "declare `{}:` on an enclosing statement or remove the label from `break`",
                                lbl.name
                            )),
                        );
                    }
                } else {
                    let target = self
                        .control_frames
                        .iter_mut()
                        .rev()
                        .find(|f| !matches!(f, ControlFrame::Label { .. }));
                    if let Some(ControlFrame::Loop { span } | ControlFrame::SwitchStmt { span }) =
                        target
                    {
                        self.break_targets.insert(*span);
                    } else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::FLOW,
                                *span,
                                "break outside of switch or loop",
                            )
                            .with_help(
                                "`break` may only be used inside a loop or `switch` statement (use `return` to exit a method)",
                            ),
                        );
                    }
                }
            }
            Stmt::Continue { label, span } => {
                if let Some(lbl) = label {
                    let found = self
                        .control_frames
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(i, f)| match f {
                            ControlFrame::Label { name, is_loop, .. } if name == &lbl.name => {
                                Some((i, *is_loop))
                            }
                            _ => None,
                        });
                    match found {
                        None => {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    lbl.span,
                                    format!("undefined label: {}", lbl.name),
                                )
                                .with_help(format!(
                                    "declare `{}:` on an enclosing loop or remove the label from `continue`",
                                    lbl.name
                                )),
                            );
                        }
                        Some((_, false)) => {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::FLOW,
                                    lbl.span,
                                    format!("not a loop label: {}", lbl.name),
                                )
                                .with_help(
                                    "`continue <label>` can only target a `for`, `while`, or `do` loop; use `break` to exit a labeled block",
                                ),
                            );
                        }
                        Some((index, true)) => {
                            if let Some(ControlFrame::Loop { span }) = self
                                .control_frames
                                .iter()
                                .skip(index + 1)
                                .find(|frame| matches!(frame, ControlFrame::Loop { .. }))
                            {
                                self.continue_targets.insert(*span);
                            }
                        }
                    }
                } else if let Some(ControlFrame::Loop { span }) = self
                    .control_frames
                    .iter()
                    .rev()
                    .find(|f| matches!(f, ControlFrame::Loop { .. }))
                {
                    self.continue_targets.insert(*span);
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::FLOW, *span, "continue outside of loop")
                            .with_help(
                                "`continue` may only be used inside a `for`, `while`, or `do` loop",
                            ),
                    );
                }
            }
            Stmt::LocalType(decl) => {
                if let Some(name_id) = decl.name()
                    && let Some(&local_internal) = self
                        .table
                        .local_class_names
                        .get(&(self.file_id, decl.span()))
                {
                    if self.early {
                        self.sema.prologue_locals.insert(local_internal);
                    }
                    // A local type may be shadowed across a class boundary, but
                    // cannot redeclare another local type in an overlapping scope.
                    let current = Symbol::intern(&self.current_class);
                    let mut duplicate = self.local_types.iter().any(|&(name, ty)| {
                        name == name_id.name
                            && self
                                .table
                                .get_class_sym(ty)
                                .is_some_and(|c| c.enclosing_class == Some(current))
                    });
                    let mut enclosing = self.table.get_class_sym(current);
                    while let Some(cls) = enclosing {
                        if cls.simple_name == name_id.name {
                            duplicate = true;
                            break;
                        }
                        enclosing = cls
                            .enclosing_class
                            .and_then(|s| self.table.get_class_sym(s));
                    }
                    if duplicate {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            name_id.span,
                            format!(
                                "class {} is already defined in {}",
                                name_id.name,
                                self.current_class.replace(['/', '$'], ".")
                            ),
                        ));
                    }
                    if !self.local_type_marks.is_empty() {
                        self.local_types.push((name_id.name, local_internal));
                    }
                    if let Some(modifiers) = decl.modifiers() {
                        // Resolve class literals and constants while the local names
                        // in the enclosing block are still in scope.
                        self.check_annotations_for_target(&modifiers.annotations, "TYPE");
                    }
                    self.check_header_annotations(decl);
                    let members = match &**decl {
                        TypeDecl::Class(d) => d.members.as_slice(),
                        TypeDecl::Interface(d) => d.members.as_slice(),
                        TypeDecl::Enum(d) => {
                            self.check_enum_constants(local_internal.as_str(), d);
                            d.members.as_slice()
                        }
                        TypeDecl::Annotation(d) => d.members.as_slice(),
                        TypeDecl::Record(d) => {
                            self.check_record(local_internal.as_str(), d);
                            d.members.as_slice()
                        }
                        TypeDecl::Error(_) => &[],
                    };
                    self.check_class_members_inner(local_internal.as_str(), members, true);
                }
            }
            Stmt::LocalVar(id, _) => self.check_local_var(self.arena.local_var(*id)),
            Stmt::Expr(expr, _) => {
                let kind = &self.arena.expr(*expr).kind;
                let is_recovery_error = expr_contains_error(self.arena, *expr);
                if !is_statement_expression(kind) && !is_recovery_error {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::INVALID_STATEMENT,
                            self.arena.expr_span(*expr),
                            "not a statement",
                        )
                        .with_help(
                            "assign the expression to a variable or use a valid statement (assignment, increment/decrement, method call, or `new`)",
                        ),
                    );
                }
                let exp = matches!(kind, ExprKind::MethodCall(_)).then_some(Type::Void);
                let prev_stmt_expr = self.stmt_expr_id.replace(*expr);
                let _ = self.check_expr(*expr, exp.as_ref());
                self.stmt_expr_id = prev_stmt_expr;
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let cond_ty =
                    self.check_expr(*cond, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.check_boolean(&cond_ty, self.arena.expr_span(*cond));
                if else_branch.is_none() && matches!(self.arena.stmt(*then_branch), Stmt::Empty(_))
                {
                    self.emit_lint_warning(
                        "empty",
                        self.arena.stmt_span(*then_branch),
                        "empty statement after if",
                    );
                }
                // Bind any `instanceof` pattern variables introduced in `cond` inside `then_branch`!
                self.push_scope();
                self.bind_condition_patterns(*cond);
                self.check_stmt_id(*then_branch);
                self.pop_scope();
                if let Some(eb) = *else_branch {
                    self.push_scope();
                    self.bind_false_condition_patterns(*cond);
                    self.check_stmt_id(eb);
                    self.pop_scope();
                    // JLS §6.3.1.5: if `else` cannot complete normally, true-branch patterns remain in scope;
                    // if `then` cannot complete normally, false-branch patterns remain in scope!
                    let then_norm = self.stmt_may_complete_normally(*then_branch);
                    let else_norm = self.stmt_may_complete_normally(eb);
                    if !then_norm && else_norm {
                        self.bind_false_condition_patterns(*cond);
                        self.sema.exiting_patterns.insert(*cond, false);
                    } else if then_norm && !else_norm {
                        self.bind_condition_patterns(*cond);
                        self.sema.exiting_patterns.insert(*cond, true);
                    }
                } else if !self.stmt_may_complete_normally(*then_branch) {
                    // JLS §6.3.1.5: `if (!(x instanceof T y)) return/throw;` -> `y` is in scope after `if`!
                    self.bind_false_condition_patterns(*cond);
                    self.sema.exiting_patterns.insert(*cond, false);
                }
            }
            Stmt::While { cond, body, .. } => {
                let cond_ty =
                    self.check_expr(*cond, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.check_boolean(&cond_ty, self.arena.expr_span(*cond));
                self.push_scope();
                self.bind_condition_patterns(*cond);
                self.control_frames
                    .push(ControlFrame::Loop { span: stmt.span() });
                self.check_stmt_id(*body);
                self.pop_scope();
                self.finish_loop(Some(*cond));
            }
            Stmt::DoWhile { body, cond, .. } => {
                self.control_frames
                    .push(ControlFrame::Loop { span: stmt.span() });
                self.check_stmt_id(*body);
                let cond_ty =
                    self.check_expr(*cond, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.check_boolean(&cond_ty, self.arena.expr_span(*cond));
                self.finish_loop(Some(*cond));
            }
            Stmt::For(f) => {
                self.push_scope();
                if let Some(fi) = &f.init {
                    match fi {
                        ForInit::LocalVar(v) => self.check_local_var(v),
                        ForInit::Exprs(es) => {
                            for &e in self.arena.expr_list(*es) {
                                if !is_statement_expression(&self.arena.expr(e).kind) {
                                    self.diagnostics.push(
                                        Diagnostic::error(
                                            DiagnosticCode::SYNTAX,
                                            self.arena.expr_span(e),
                                            "not a statement",
                                        )
                                        .with_help(
                                            "only assignments, increments/decrements, method calls, and `new` expressions are allowed in `for` init",
                                        ),
                                    );
                                    continue;
                                }
                                let _ = self.check_expr(e, Some(&Type::Void));
                            }
                        }
                    }
                }
                if let Some(c) = f.cond {
                    let ct = self.check_expr(c, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                    self.check_boolean(&ct, self.arena.expr_span(c));
                    self.bind_condition_patterns(c);
                }
                for &u in self.arena.expr_list(f.update) {
                    if !is_statement_expression(&self.arena.expr(u).kind) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::SYNTAX,
                                self.arena.expr_span(u),
                                "not a statement",
                            )
                            .with_help(
                                "only assignments, increments/decrements, method calls, and `new` expressions are allowed in `for` update",
                            ),
                        );
                        continue;
                    }
                    let _ = self.check_expr(u, Some(&Type::Void));
                }
                self.control_frames
                    .push(ControlFrame::Loop { span: stmt.span() });
                self.check_stmt_id(f.body);
                self.pop_scope();
                self.finish_loop(f.cond);
            }
            Stmt::EnhancedFor(ef) => {
                self.check_typed_annotations(
                    &ef.modifiers.annotations,
                    "LOCAL_VARIABLE",
                    &ef.ty,
                    0,
                );
                let iter_ty = self.check_expr(ef.iterable, None);
                let elem_ty =
                    self.extract_iterable_element(&iter_ty, self.arena.expr_span(ef.iterable));
                let var_ty = if matches!(ef.ty, TypeRef::Var(_)) {
                    elem_ty
                } else {
                    let mut t = self.resolve_local_or_type_ref(&ef.ty);
                    self.check_raw_type_warning(&ef.ty, &t);
                    for _ in 0..ef.extra_dims {
                        t = Type::Array(Arc::new(t));
                    }
                    if !elem_ty.is_error()
                        && !t.is_error()
                        && !is_assignable(self.table, &t, &elem_ty)
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                ef.span,
                                format!("incompatible types: {elem_ty} cannot be converted to {t}"),
                            )
                            .with_help(format!(
                                "change the loop variable type to `{elem_ty}` (or `var`)"
                            )),
                        );
                    }
                    t
                };
                self.push_scope();
                self.declare_local(
                    &ef.name.name,
                    var_ty,
                    ef.modifiers.flags.contains(ModifierFlags::FINAL),
                    None,
                    ef.name.span,
                );
                self.control_frames
                    .push(ControlFrame::Loop { span: stmt.span() });
                self.check_stmt_id(ef.body);
                let _ = self.control_frames.pop();
                self.pop_scope();
            }
            Stmt::Switch(sw) => {
                let _ = self.check_switch(sw, false, None);
            }
            Stmt::Try(try_stmt) => {
                // A non-completing finally cancels transfers from the protected
                // statements, but preserves earlier transfers and its own.
                let saved = try_stmt.finally.as_ref().map(|fin| {
                    (
                        fin,
                        std::mem::take(&mut self.break_targets),
                        std::mem::take(&mut self.continue_targets),
                    )
                });
                self.push_scope();
                for res in &try_stmt.resources {
                    match res {
                        TryResource::VarDecl {
                            modifiers,
                            ty,
                            name,
                            init,
                            ..
                        } => {
                            self.check_typed_annotations(
                                &modifiers.annotations,
                                "LOCAL_VARIABLE",
                                ty,
                                0,
                            );
                            // JLS 6.3 and 14.20.3. The implicitly final resource
                            // is already in scope, but unassigned, in its own initializer.
                            let res_ty = if matches!(ty, TypeRef::Var(_)) {
                                self.declare_local(&name.name, Type::Error, true, None, name.span);
                                let inferred = self.infer_local_type(*init, name.span);
                                if let Some(local) = self
                                    .locals
                                    .iter_mut()
                                    .rev()
                                    .find(|v| v.decl_span == name.span)
                                {
                                    local.ty = inferred.clone();
                                }
                                inferred
                            } else {
                                let t = self.resolve_local_or_type_ref(ty);
                                self.declare_local(&name.name, t.clone(), true, None, name.span);
                                let init_ty = self.check_expr(*init, Some(&t));
                                self.check_assignable(&t, &init_ty, *init);
                                t
                            };
                            // Record the resource type even for unnamed `_` variables so Phase 5
                            // checks implicit `AutoCloseable.close()` exceptions.
                            self.sema.set_local_decl_type(name.span, res_ty.clone());
                            let auto_close = Type::class("java/lang/AutoCloseable");
                            if !res_ty.is_error() && !is_subtype(self.table, &res_ty, &auto_close) {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::TYPE_MISMATCH,
                                        name.span,
                                        format!(
                                            "incompatible types: try-with-resources not applicable to variable type {res_ty}"
                                        ),
                                    )
                                    .with_help(
                                        "try-with-resources variables must implement `java.lang.AutoCloseable`",
                                    ),
                                );
                            }
                        }
                        TryResource::Expr(expr) => {
                            let res_ty = self.check_expr(*expr, None);
                            let auto_close = Type::class("java/lang/AutoCloseable");
                            if !res_ty.is_error() && !is_subtype(self.table, &res_ty, &auto_close) {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::TYPE_MISMATCH,
                                        self.arena.expr_span(*expr),
                                        format!(
                                            "incompatible types: try-with-resources not applicable to expression type {res_ty}"
                                        ),
                                    )
                                    .with_help(
                                        "try-with-resources expressions must implement `java.lang.AutoCloseable`",
                                    ),
                                );
                            }
                        }
                    }
                }
                self.check_block(&try_stmt.body);
                self.pop_scope();
                for catch in &try_stmt.catches {
                    self.check_typed_annotations(
                        &catch.modifiers.annotations,
                        "PARAMETER",
                        &catch.ty,
                        0,
                    );
                    self.push_scope();
                    let catch_ty = self.resolve_local_or_type_ref(&catch.ty);
                    let throwable = Type::throwable();
                    let is_multi_catch = matches!(catch.ty, TypeRef::Union(..));
                    let catch_alts = match catch_ty {
                        Type::Intersection(alts) => alts.to_vec(),
                        other => vec![other],
                    };
                    for alt in &catch_alts {
                        if !alt.is_error()
                            && (!matches!(alt, Type::Class(_))
                                || !is_subtype(self.table, alt, &throwable))
                        {
                            let message = if matches!(alt, Type::TypeVar(_)) {
                                format!("unexpected type: required exception class, found {alt}")
                            } else {
                                format!(
                                    "incompatible types: {alt} cannot be converted to Throwable"
                                )
                            };
                            self.diagnostics.push(
                                Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, catch.span, message)
                                    .with_help("`catch` parameters must be subclasses of `java.lang.Throwable`"),
                            );
                        }
                    }
                    let effective = catch_alts
                        .iter()
                        .cloned()
                        .reduce(|a, b| lub(self.table, &a, &b))
                        .unwrap_or(throwable);
                    self.sema.catch_alt_types.insert(catch.span, catch_alts);
                    self.sema.precise_rethrow_params.insert(catch.name.span);
                    self.declare_local(
                        &catch.name.name,
                        effective,
                        is_multi_catch || catch.modifiers.flags.contains(ModifierFlags::FINAL),
                        None,
                        catch.name.span,
                    );
                    self.check_block(&catch.body);
                    self.pop_scope();
                }
                if let Some((fin, prior_breaks, prior_continues)) = saved {
                    let breaks = std::mem::replace(&mut self.break_targets, prior_breaks);
                    let continues = std::mem::replace(&mut self.continue_targets, prior_continues);
                    self.check_block(fin);
                    if self.end_reachable(fin.stmts) {
                        self.break_targets.extend(breaks);
                        self.continue_targets.extend(continues);
                    }
                }
            }
            Stmt::Synchronized(s) => {
                let ty = self.check_expr(s.expr, None);
                if !ty.is_error() && (!ty.is_reference() || matches!(ty, Type::Null)) {
                    let help = if ty == Type::Null {
                        "`synchronized` requires a non-null object reference lock, not `null`"
                    } else {
                        "`synchronized` requires an object reference lock, not a primitive value"
                    };
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(s.expr),
                            format!("unexpected type: required reference, found {ty}"),
                        )
                        .with_help(help),
                    );
                }
                self.check_block(&s.body);
            }
            Stmt::Return { value, span } => {
                if self.early && matches!(self.member_context, MemberContext::Constructor) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::FLOW,
                        *span,
                        "cannot return before the explicit constructor invocation",
                    ));
                }
                if matches!(
                    self.member_context,
                    MemberContext::StaticInit | MemberContext::InstanceInit
                ) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::FLOW,
                        *span,
                        "return outside method",
                    ));
                }
                if !self.switch_contexts.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            *span,
                            "attempt to return out of a switch expression",
                        )
                        .with_help("use `yield <value>;` to produce a value from a switch expression block"),
                    );
                }
                let expected = self.return_type.clone();
                match (*value, &expected) {
                    (Some(expr), Type::Void) => {
                        let _ = self.check_expr(expr, None);
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                *span,
                                "incompatible types: unexpected return value",
                            )
                            .with_help(
                                "remove the returned value, or change the method's return type from `void`",
                            ),
                        );
                    }
                    (None, t) if *t != Type::Void && !t.is_error() => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                *span,
                                "incompatible types: missing return value",
                            )
                            .with_help(format!("return a value of type `{t}`")),
                        );
                    }
                    (Some(expr), t) => {
                        let actual = self.check_expr(expr, Some(t));
                        self.check_assignable(t, &actual, expr);
                    }
                    (None, _) => {}
                }
            }
            Stmt::Throw { value, .. } => self.check_throw(*value),
            Stmt::Yield { value, span } => {
                let Some(ctx) = self.switch_contexts.last() else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            *span,
                            "yield outside of switch expression",
                        )
                        .with_help(
                            "`yield` is only valid inside a `switch` expression; use `return` to return from a method",
                        ),
                    );
                    let _ = self.check_expr(*value, None);
                    return;
                };
                let expected_ty = ctx.expected.clone();
                let inv_phase = ctx.invocation_phase;
                let saved_inv = std::mem::replace(&mut self.invocation_switch, inv_phase);
                let ty = self.check_switch_result_expr(*value, expected_ty.as_ref());
                self.invocation_switch = saved_inv;
                if let Some(ctx) = self.switch_contexts.last_mut() {
                    ctx.yield_types.push((*value, ty));
                }
            }
            Stmt::Assert { cond, message, .. } => {
                let ct = self.check_expr(*cond, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.check_boolean(&ct, self.arena.expr_span(*cond));
                if let Some(msg) = *message {
                    let mt = self.check_expr(msg, None);
                    if mt == Type::Void {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                self.arena.expr_span(msg),
                                "'void' type not allowed here",
                            )
                            .with_help("the assertion detail expression must produce a value"),
                        );
                    }
                }
            }
            Stmt::Labeled {
                label, stmt: inner, ..
            } => {
                let dup = self
                    .control_frames
                    .iter()
                    .any(|f| matches!(f, ControlFrame::Label { name, .. } if name == &label.name));
                if dup {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            label.span,
                            format!("label {} already in use", label.name),
                        )
                        .with_help("choose a distinct label name for this nested statement"),
                    );
                }
                let is_loop = is_labeled_loop(self.arena, *inner);
                self.control_frames.push(ControlFrame::Label {
                    span: stmt.span(),
                    name: label.name,
                    is_loop,
                });
                self.check_stmt_id(*inner);
                let _ = self.control_frames.pop();
            }
            Stmt::ExplicitConstructorCall(call) => {
                if self.ctor_call != Some(stmt.span()) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            stmt.span(),
                            "constructor invocation must occur once at top level in a constructor",
                        )
                        .with_help(
                            "place a single `super(...)` or `this(...)` call directly in the constructor body",
                        ),
                    );
                    return;
                }
                let Some(cls) = self.table.get_class(&self.current_class) else {
                    return;
                };
                let target_ct = if call.is_super {
                    if cls.kind == ClassKind::Enum {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            stmt.span(),
                            "call to super not allowed in enum constructor",
                        ));
                        return;
                    }
                    if cls.super_class.as_ref().is_some_and(Type::contains_error) {
                        for &arg in self.arena.expr_list(call.args) {
                            let _ = self.check_expr(arg, Some(&Type::Error));
                        }
                        return;
                    }
                    cls.super_class
                        .clone()
                        .and_then(|t| match t {
                            Type::Class(ct) => Some(ct),
                            _ => None,
                        })
                        .unwrap_or_else(|| ClassType::simple("java/lang/Object"))
                } else {
                    // A this(...) call retains the enclosing class's type arguments.
                    default_class_type_with_owner(self.table, &cls)
                };
                if call.is_super
                    && let Some(sc) = self.table.get_class_sym(target_ct.internal_name)
                    && !self.check_super_enclosing(
                        &cls,
                        &target_ct,
                        &sc,
                        call.qualifier,
                        stmt.span(),
                    )
                {
                    return;
                }
                let type_args = self.resolve_invocation_type_args(&call.type_args);
                if let Some((res, _)) = self.resolve_call_ext(
                    &target_ct,
                    "<init>",
                    &type_args,
                    self.arena.expr_list(call.args),
                    None,
                    stmt.span(),
                    true,
                    call.is_super,
                ) {
                    let throws = std::mem::take(&mut self.last_call_throws);
                    if !throws.is_empty() {
                        self.sema.ctor_call_throws.insert(stmt.span(), throws);
                    }
                    self.sema.ctor_call_resolutions.insert(stmt.span(), res);
                }
            }
        }
    }

    // JLS 6.3.2 and 14.22. Pattern scope is decided during attribution, before
    // the definite-assignment pass. Use the resolved targets of breaks so a
    // break inside a nested loop cannot make an outer infinite loop complete.
    fn end_reachable(&self, stmts: crate::ast::StmtList) -> bool {
        self.arena
            .stmt_list(stmts)
            .last()
            .is_none_or(|&s| self.stmt_may_complete_normally(s))
    }

    fn stmt_may_complete_normally(&self, id: StmtId) -> bool {
        let stmt = self.arena.stmt(id);
        if self.break_targets.contains(&stmt.span()) {
            return true;
        }
        let always_true = |cond| matches!(self.sema.get_const(cond), Some(ConstValue::Bool(true)));
        crate::grow_stack(|| match stmt {
            Stmt::Return { .. }
            | Stmt::Throw { .. }
            | Stmt::Break { .. }
            | Stmt::Continue { .. }
            | Stmt::Yield { .. } => false,
            Stmt::Block(b) => self.end_reachable(b.stmts),
            Stmt::Synchronized(s) => self.end_reachable(s.body.stmts),
            Stmt::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } => {
                self.stmt_may_complete_normally(*then_branch)
                    || self.stmt_may_complete_normally(*eb)
            }
            Stmt::Labeled { stmt, .. } => self.stmt_may_complete_normally(*stmt),
            Stmt::While { cond, .. } => !always_true(*cond),
            Stmt::DoWhile { body, cond, .. } => {
                !always_true(*cond)
                    && (self.continue_targets.contains(&stmt.span())
                        || self.stmt_may_complete_normally(*body))
            }
            Stmt::For(f) => f.cond.is_some_and(|c| !always_true(c)),
            Stmt::Try(t) => {
                t.finally
                    .as_ref()
                    .is_none_or(|f| self.end_reachable(f.stmts))
                    && (self.end_reachable(t.body.stmts)
                        || t.catches.iter().any(|c| self.end_reachable(c.body.stmts)))
            }
            Stmt::Switch(sw) => {
                let exhaustive = self.sema.exhaustive_switches.contains(&sw.span)
                    || sw
                        .arms
                        .iter()
                        .flat_map(|a| &a.labels)
                        .any(|l| matches!(l, SwitchLabel::Default(_)));
                let completes = |arm: &crate::ast::SwitchArm| match &arm.body {
                    SwitchArmBody::Expr(_) => true,
                    SwitchArmBody::Throw(..) => false,
                    SwitchArmBody::Block(b) => self.end_reachable(b.stmts),
                    SwitchArmBody::Stmts(stmts) => self.end_reachable(*stmts),
                };
                !exhaustive
                    || if sw.is_rule_style {
                        sw.arms.iter().any(completes)
                    } else {
                        sw.arms.last().is_none_or(completes)
                    }
            }
            _ => true,
        })
    }

    fn finish_loop(&mut self, cond: Option<ExprId>) {
        if let Some(ControlFrame::Loop { span }) = self.control_frames.pop()
            && !self.break_targets.contains(&span)
            && let Some(cond) = cond
        {
            self.bind_false_condition_patterns(cond);
            self.sema.exiting_patterns.insert(cond, false);
        }
    }

    fn bind_condition_patterns(&mut self, expr_id: ExprId) {
        self.bind_pattern_outcome(expr_id, true);
    }

    fn bind_false_condition_patterns(&mut self, expr_id: ExprId) {
        self.bind_pattern_outcome(expr_id, false);
    }

    fn bind_pattern_outcome(&mut self, expr_id: ExprId, when_true: bool) {
        visit_condition_patterns(self.arena, expr_id, when_true, &mut |value, pat| {
            let src = self.sema.get_type(value).clone();
            self.bind_pattern(pat, Some(&src), false);
        });
    }

    // JLS 6.3.1.1-2. These bindings are introduced on alternative paths and
    // never share a lexical scope, so ordinary redeclaration checks miss them.
    fn check_alternative_bindings(&mut self, left: ExprId, right: ExprId, when_true: bool) {
        fn names(pat: &Pattern, visit: &mut impl FnMut(Symbol, Span)) {
            match pat {
                Pattern::Type { name: Some(id), .. } if id.name != "_" => visit(id.name, id.span),
                Pattern::Record { components, .. } => {
                    for component in components {
                        names(component, visit);
                    }
                }
                _ => {}
            }
        }

        let mut bound = AHashSet::new();
        visit_condition_patterns(self.arena, left, when_true, &mut |_, pat| {
            names(pat, &mut |name, _| {
                bound.insert(name);
            });
        });
        if bound.is_empty() {
            return;
        }
        visit_condition_patterns(self.arena, right, when_true, &mut |_, pat| {
            names(pat, &mut |name, span| {
                if bound.contains(&name) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::DUPLICATE,
                        span,
                        format!("illegal attempt to redefine an existing match binding: {name}"),
                    ));
                }
            });
        });
    }

    fn valid_reference_pattern(&self, source: &Type, target: &Type) -> bool {
        source.is_error()
            || target.is_error()
            || (!source.is_primitive()
                && !target.is_primitive()
                && is_castable(self.table, target, source)
                && is_checked_instanceof(self.table, source, target))
    }

    // A condition is checked once but may be rebound in several flow scopes.
    #[expect(
        clippy::too_many_lines,
        reason = "Handles unnamed, type, and recursive record patterns with type inference and duplicate checks"
    )]
    fn bind_pattern(&mut self, pat: &Pattern, expected_ty: Option<&Type>, validate: bool) {
        match pat {
            Pattern::Unnamed(_) => {}
            Pattern::Type {
                modifiers,
                ty,
                name,
                ..
            } => {
                if validate {
                    if matches!(ty, TypeRef::Var(_)) {
                        // JLS §14.30.1: `@Target(ElementType.TYPE_USE)` is permitted on `var`
                        // inside a pattern (e.g. `R(@A var i)`), unlike local variable statements.
                        self.check_annotations_for_target(&modifiers.annotations, "LOCAL_VARIABLE");
                    } else {
                        self.check_typed_annotations(
                            &modifiers.annotations,
                            "LOCAL_VARIABLE",
                            ty,
                            0,
                        );
                    }
                }
                let resolved = if matches!(ty, TypeRef::Var(_)) {
                    expected_ty.cloned().unwrap_or_else(Type::object)
                } else {
                    self.resolve_local_or_type_ref(ty)
                };
                if let Some(id) = name {
                    if !validate
                        && self
                            .diagnostics
                            .items()
                            .iter()
                            .any(|d| d.code == DiagnosticCode::DUPLICATE && d.span == id.span)
                    {
                        return;
                    }
                    self.declare_local(
                        &id.name,
                        resolved,
                        modifiers.flags.contains(ModifierFlags::FINAL),
                        None,
                        id.span,
                    );
                }
            }
            Pattern::Record { ty, components, .. } => {
                let rec_ty = self.resolve_local_or_type_ref(ty);
                if validate
                    && !rec_ty.is_error()
                    && self
                        .table
                        .get_class_sym(rec_ty.internal_symbol())
                        .is_none_or(|c| {
                            c.kind != ClassKind::Record
                                || components.len() != c.record_components.len()
                        })
                {
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, pat.span(), "invalid record pattern")
                            .with_help("ensure the pattern names a `record` type with the exact number of component subpatterns"),
                    );
                }
                let comp_types: Vec<Type> = if let Type::Class(ct) = &rec_ty
                    && let Some(cls) = self.table.get_class(&ct.internal_name)
                {
                    // JLS §18.5.5: constrain the generic record against the selector.
                    // The selector can itself be a parameterized superinterface.
                    let subst = if ct.args.is_empty()
                        && !cls.type_params.is_empty()
                        && let Some(source) = expected_ty.and_then(type_to_class_type)
                    {
                        let mut inference = InferenceContext::new(
                            cls.type_params.iter().map(|p| (p.name, p.upper_bound())),
                        )
                        .with_owner_filter(cls.internal_name);
                        inference.constrain_return(
                            self.table,
                            &default_class_type(&cls),
                            &Type::Class(source),
                        );
                        inference.resolve(self.table)
                    } else {
                        crate::types::hierarchy::build_type_param_subst(self.table, ct)
                    };
                    cls.record_components
                        .iter()
                        .map(|rc| rc.ty.substitute(&subst))
                        .collect()
                } else {
                    Vec::new()
                };
                for (idx, sub_pat) in components.iter().enumerate() {
                    if let Some(component) = comp_types.get(idx) {
                        if validate
                            && let Pattern::Type { ty, .. } | Pattern::Record { ty, .. } = sub_pat
                            && !matches!(ty, TypeRef::Var(_))
                        {
                            let target = self.resolve_pattern_type_silent(ty);
                            if component != &target
                                && !self.valid_reference_pattern(component, &target)
                            {
                                self.diagnostics.push(
                                    Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, ty.span(),
                                        format!("incompatible types: {component} cannot be converted to {target}"))
                                    .with_help("use a pattern compatible with the record component type"),
                                );
                            }
                        }
                        let tid = self.sema.type_arena.intern(component.clone());
                        self.sema
                            .pattern_component_types
                            .insert(sub_pat.span(), tid);
                    }
                    self.bind_pattern(sub_pat, comp_types.get(idx), validate);
                }
            }
        }
    }

    fn check_value_expr(&mut self, expr_id: ExprId, expected: Option<&Type>) -> Type {
        let ty = self.check_expr(expr_id, expected);
        if ty != Type::Void {
            return ty;
        }
        self.diagnostics.push(Diagnostic::error(
            DiagnosticCode::TYPE_MISMATCH,
            self.arena.expr_span(expr_id),
            "'void' type not allowed here",
        ));
        Type::Error
    }

    fn check_switch_result_expr(&mut self, expr_id: ExprId, expected: Option<&Type>) -> Type {
        let actual = self.check_expr(expr_id, expected);
        if actual == Type::Void {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    self.arena.expr_span(expr_id),
                    "'void' type not allowed here",
                )
                .with_help("a `switch` expression arm must produce a value or throw an exception"),
            );
            return Type::Error;
        }
        if let Some(phase) = self.invocation_switch
            && let Some(exp) = expected
        {
            if !actual.is_error()
                && !exp.is_error()
                && !(if phase == 0 {
                    is_subtype_unchecked(self.table, &actual, exp)
                } else {
                    is_assignable(self.table, exp, &actual)
                })
            {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        self.arena.expr_span(expr_id),
                        "incompatible switch result",
                    )
                    .with_help(format!("produce a value assignable to `{exp}`")),
                );
            }
        } else if let Some(exp) = expected
            && !exp.is_error()
            && *exp != Type::Void
            && !exp.is_object()
            && !type_contains_method_tag(exp)
        {
            self.check_assignable(exp, &actual, expr_id);
        }
        actual
    }

    fn check_throw(&mut self, value: ExprId) {
        let ty = self.check_expr(value, Some(&Type::throwable()));
        if !ty.is_error() && !is_subtype(self.table, &ty, &Type::throwable()) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    self.arena.expr_span(value),
                    format!("incompatible types: {ty} cannot be converted to Throwable"),
                )
                .with_help("only instances of `java.lang.Throwable` (e.g., `Exception` or `Error`) can be thrown"),
            );
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles classic and arrow switch arms, enum labels, guards, pattern bindings, yield types, and target checking"
    )]
    fn check_switch(&mut self, sw: &SwitchBlock, is_expr: bool, expected: Option<&Type>) -> Type {
        #[cfg(test)]
        SWITCH_CHECKS.set(SWITCH_CHECKS.get() + 1);
        let diagnostic_start = self.diagnostics.items().len();
        let switch_inv_phase = self.invocation_switch;
        self.invocation_switch = None;
        let sel_ty = self.check_value_expr(sw.selector, None);
        self.invocation_switch = switch_inv_phase;
        if matches!(sel_ty, Type::Null) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    self.arena.expr_span(sw.selector),
                    "selector type of a switch cannot be null",
                )
                .with_help("cast `null` to a reference type (e.g., `(Object) null`)"),
            );
        } else if matches!(
            sel_ty,
            Type::Primitive(
                PrimitiveKind::Boolean
                    | PrimitiveKind::Long
                    | PrimitiveKind::Float
                    | PrimitiveKind::Double
            )
        ) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::VERSION,
                    self.arena.expr_span(sw.selector),
                    "primitive types in switch are a preview feature and are disabled by default",
                )
                .with_help("use --enable-preview with the current source release"),
            );
        }
        let enum_owner = if let Type::Class(ct) = &sel_ty
            && self
                .table
                .get_class(&ct.internal_name)
                .is_some_and(|c| c.kind == ClassKind::Enum)
        {
            Some(ct.internal_name)
        } else {
            None
        };

        let accepts_constants = matches!(
            self.operand_primitive(&sel_ty),
            Some(
                PrimitiveKind::Byte
                    | PrimitiveKind::Short
                    | PrimitiveKind::Char
                    | PrimitiveKind::Int
            )
        ) || sel_ty.is_string();
        let is_legacy_selector = accepts_constants || enum_owner.is_some();
        let saved_control = if is_expr {
            Some(std::mem::take(&mut self.control_frames))
        } else {
            self.control_frames
                .push(ControlFrame::SwitchStmt { span: sw.span });
            None
        };
        // A nested switch statement leaves the enclosing yield target intact.
        if is_expr {
            self.switch_contexts.push(SwitchContext {
                expected: expected.cloned(),
                yield_types: Vec::new(),
                invocation_phase: switch_inv_phase,
            });
        }
        let mut arm_types = Vec::new();
        // JLS §6.3: Classic `switch` arms (`case X: stmts`) share ONE scope across the whole switch block,
        // whereas arrow arms (`case X -> ...`) each have their own scope.
        let is_classic = sw
            .arms
            .iter()
            .any(|a| matches!(a.body, SwitchArmBody::Stmts(_)));
        if is_classic {
            self.push_scope();
        }

        // Track duplicate case labels (JLS §14.11.1) and whether the switch has patterns/null.
        let mut preceding_patterns = Vec::<(Type, &Pattern)>::new();
        let mut seen_labels: AHashSet<SwitchCaseKey> = AHashSet::new();
        let mut has_default = false;
        let mut has_null_default = false;
        let mut has_patterns_or_null = false;
        let mut has_unguarded_unconditional_pat = false;
        let mut unguarded_keys: AHashSet<SwitchCaseKey> = AHashSet::new();

        for arm in &sw.arms {
            if !is_classic {
                self.push_scope();
            }
            let group_start = self.locals.len();
            let mut arm_patterns = Vec::new();
            if arm.labels.len() > 1
                && let Some(span) = super::flow::binding_pattern_span(arm)
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::FLOW,
                    span,
                    "a pattern that declares a variable must be the only case label",
                ));
            }
            let arm_has_null = arm.labels.iter().any(|l| matches!(l, SwitchLabel::Null(_)));
            let arm_has_pattern = arm
                .labels
                .iter()
                .any(|l| matches!(l, SwitchLabel::Pattern(_)));
            let arm_has_expr = arm.labels.iter().any(|l| matches!(l, SwitchLabel::Expr(_)));
            let arm_has_default = arm
                .labels
                .iter()
                .any(|l| matches!(l, SwitchLabel::Default(_)));
            if arm_has_null && (arm_has_pattern || arm_has_expr) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::SYNTAX,
                        arm.span,
                        "invalid case label combination",
                    )
                    .with_help(
                        "`case null` may only be combined with `default`, not with patterns or constant labels",
                    ),
                );
            } else if (arm_has_pattern && (arm_has_expr || arm_has_default))
                || (arm_has_expr && arm_has_default)
            {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::SYNTAX,
                        arm.span,
                        "invalid case label combination",
                    )
                    .with_help(
                        "separate constant labels, pattern labels, and `default` into distinct `case` clauses",
                    ),
                );
            }
            for label in &arm.labels {
                match label {
                    SwitchLabel::Default(dspan) => {
                        has_default = true;
                        has_null_default |= arm_has_null;
                        if !seen_labels.insert(SwitchCaseKey::Default) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    *dspan,
                                    "duplicate default label",
                                )
                                .with_help("a `switch` may contain at most one `default` label"),
                            );
                        }
                    }
                    SwitchLabel::Null(nspan) => {
                        has_patterns_or_null = true;
                        if has_default {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                *nspan,
                                "this case label is dominated by a preceding default label",
                            ));
                        }
                        if sel_ty.is_primitive() {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    *nspan,
                                    format!("null cannot be converted to {sel_ty}"),
                                )
                                .with_help("remove the `null` case or use a reference selector"),
                            );
                        }
                        if !seen_labels.insert(SwitchCaseKey::Null) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    *nspan,
                                    "duplicate case label: null",
                                )
                                .with_help("remove the duplicate `case null` label"),
                            );
                        }
                    }
                    SwitchLabel::Pattern(pat) => {
                        has_patterns_or_null = true;
                        if let Pattern::Type { ty, .. } | Pattern::Record { ty, .. } = pat {
                            let raw_rty = self.resolve_pattern_type_silent(ty);
                            let rty = if matches!(pat, Pattern::Record { .. }) {
                                self.infer_record_pattern_type(&raw_rty, Some(&sel_ty))
                            } else {
                                raw_rty
                            };
                            if !self.valid_reference_pattern(&sel_ty, &rty) {
                                let message = format!(
                                    "incompatible types: {sel_ty} cannot be safely converted to {rty}"
                                );
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::TYPE_MISMATCH,
                                        pat.span(),
                                        message,
                                    )
                                    .with_help(
                                        "use a checked pattern compatible with the switch selector",
                                    ),
                                );
                            }
                            if has_default {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    pat.span(),
                                    "this case label is dominated by a preceding default label",
                                ));
                            } else if let Some((dom_ty, earlier)) = preceding_patterns
                                .iter()
                                .chain(&arm_patterns)
                                .find(|(p, earlier)| {
                                    is_subtype(self.table, &rty, p)
                                        && self.dominates_components(earlier, pat)
                                })
                            {
                                let dom_span = earlier.span();
                                let mut diag = Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    pat.span(),
                                    "this case label is dominated by a preceding case label",
                                )
                                .with_help(
                                    "place more specific pattern cases before broader supertype cases",
                                );
                                if !dom_span.file.is_synthetic() && dom_span != pat.span() {
                                    diag = diag.with_label(Label::secondary(
                                        dom_span,
                                        format!("dominated by `{dom_ty}` case here"),
                                    ));
                                }
                                self.diagnostics.push(diag);
                            }
                            arm_patterns.push((rty, pat));
                        }
                        self.bind_pattern(pat, Some(&sel_ty), true);
                    }
                    SwitchLabel::Expr(e) => {
                        // A standalone default can precede constants. A combined
                        // null/default label dominates every subsequent label.
                        if has_null_default {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                self.arena.expr_span(*e),
                                "this case label is dominated by a preceding case null, default label",
                            ));
                        }
                        // Enum switch labels allow unqualified enum constant names (`case RED:`).
                        let case_key = if let (Some(owner), ExprKind::Ident(id)) =
                            (&enum_owner, &self.arena.expr(*e).kind)
                            && let Some(cls) = self.table.get_class(owner)
                            && cls
                                .enum_constants
                                .iter()
                                .any(|c| c.as_str() == id.name.as_str())
                            && let Some(field) = cls.fields.iter().find(|f| f.name == id.name)
                        {
                            self.sema.set_type(*e, field.ty.clone());
                            self.sema.set_resolution(
                                *e,
                                Resolution::Field {
                                    owner: *owner,
                                    name: field.name,
                                    is_static: true,
                                    ty: field.ty.clone(),
                                    descriptor: Symbol::intern(&field.ty.descriptor()),
                                    decl_span: field.span,
                                },
                            );
                            Some(SwitchCaseKey::Enum(*owner, field.name))
                        } else {
                            let saved_inv = self.invocation_switch.take();
                            let _ = self.check_expr(*e, Some(&sel_ty));
                            self.invocation_switch = saved_inv;
                            let is_enum_constant_name = match &self.arena.expr(*e).kind {
                                ExprKind::Ident(_) => true,
                                ExprKind::FieldAccess { receiver, .. } => matches!(
                                    self.sema.get_resolution(*receiver),
                                    Some(Resolution::Type(_))
                                ),
                                _ => false,
                            };
                            if is_enum_constant_name
                                && let Some(Resolution::Field { owner, name, .. }) =
                                    self.sema.get_resolution(*e)
                            {
                                let decl_owner = self.sema.field_declaration_owner(*e, *owner);
                                if self.table.get_class_sym(decl_owner).is_some_and(|c| {
                                    c.enum_constants.iter().any(|n| n == name.as_str())
                                }) {
                                    Some(SwitchCaseKey::Enum(decl_owner, *name))
                                } else {
                                    self.sema.get_const(*e).map(switch_key_from_const)
                                }
                            } else {
                                self.sema.get_const(*e).map(switch_key_from_const)
                            }
                        };
                        let label_ty = self.sema.get_type(*e).clone();
                        if !label_ty.is_error() {
                            if matches!(case_key, Some(SwitchCaseKey::Enum(..)))
                                && !self.version.supports_pattern_switch()
                                && !matches!(self.arena.expr(*e).kind, ExprKind::Ident(_))
                            {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::VERSION,
                                        self.arena.expr_span(*e),
                                        "qualified enum labels require source 21 or higher",
                                    )
                                    .with_help("use the unqualified enum constant name"),
                                );
                            } else if !sel_ty.is_error()
                                && !accepts_constants
                                && case_key.is_some()
                                && !matches!(case_key, Some(SwitchCaseKey::Enum(..)))
                            {
                                let message = format!(
                                    "constant label is not compatible with switch selector type {sel_ty}"
                                );
                                self.diagnostics.push(
                                    Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, self.arena.expr_span(*e), message)
                                        .with_help("use a pattern or an enum constant compatible with the selector"),
                                );
                            } else {
                                self.check_assignable(&sel_ty, &label_ty, *e);
                            }
                            let effective_label_ty = if matches!(
                                sel_ty.unboxed(),
                                Some(
                                    PrimitiveKind::Byte
                                        | PrimitiveKind::Short
                                        | PrimitiveKind::Char
                                )
                            ) && self
                                .sema
                                .get_const(*e)
                                .and_then(ConstValue::as_i32)
                                .is_some()
                            {
                                sel_ty.clone()
                            } else {
                                label_ty.boxed()
                            };
                            if let Some((dom_ty, earlier)) = preceding_patterns
                                .iter()
                                .find(|(p, _)| is_subtype(self.table, &effective_label_ty, p))
                            {
                                let dom_span = earlier.span();
                                let expr_span = self.arena.expr_span(*e);
                                let mut diag = Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    expr_span,
                                    "this case label is dominated by a preceding case label",
                                )
                                .with_help(
                                    "place constant case labels before pattern cases that cover the same type",
                                );
                                if !dom_span.file.is_synthetic() && dom_span != expr_span {
                                    diag = diag.with_label(Label::secondary(
                                        dom_span,
                                        format!("dominated by `{dom_ty}` case here"),
                                    ));
                                }
                                self.diagnostics.push(diag);
                            }
                            if case_key.is_none() {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::TYPE_MISMATCH,
                                        self.arena.expr_span(*e),
                                        "constant expression required",
                                    )
                                    .with_help(
                                        "`case` labels must be compile-time constants (`final` primitive/String initialized to a constant) or enum constants",
                                    ),
                                );
                            }
                        }
                        if let Some(key) = case_key {
                            if !seen_labels.insert(key.clone()) {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::DUPLICATE,
                                        self.arena.expr_span(*e),
                                        "duplicate case label",
                                    )
                                    .with_help("remove or combine the duplicate `case` value"),
                                );
                            }
                            if arm.guard.is_none() {
                                unguarded_keys.insert(key);
                            }
                        }
                    }
                }
            }
            if let Some(guard) = arm.guard {
                has_patterns_or_null = true;
                if !arm
                    .labels
                    .iter()
                    .any(|l| matches!(l, SwitchLabel::Pattern(_)))
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::SYNTAX,
                        self.arena.expr_span(guard),
                        "guards are only allowed for case labels with a pattern",
                    ));
                }
                let saved_inv = self.invocation_switch.take();
                let gt = self.check_expr(guard, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.invocation_switch = saved_inv;
                self.check_boolean(&gt, self.arena.expr_span(guard));
                if matches!(self.sema.get_const(guard), Some(ConstValue::Bool(false))) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(guard),
                            "switch guard is a constant expression with value false",
                        )
                        .with_help("remove the unreachable case or change its guard"),
                    );
                }
                self.bind_condition_patterns(guard);
            }
            let bindings_end = self.locals.len();
            if self.is_unguarded(arm.guard) {
                // Deconstruction can cover a type while still failing on null components.
                for label in &arm.labels {
                    if let SwitchLabel::Pattern(pat @ Pattern::Type { .. }) = label
                        && self.pattern_covers_type(&sel_ty, pat)
                    {
                        has_unguarded_unconditional_pat = true;
                        self.sema.unconditional_patterns.insert(pat.span());
                    }
                }
                preceding_patterns.extend(arm_patterns);
            }
            match &arm.body {
                SwitchArmBody::Expr(e) => {
                    if is_expr {
                        let arm_ty = self.check_switch_result_expr(*e, expected);
                        arm_types.push((*e, arm_ty));
                    } else if !is_statement_expression(&self.arena.expr(*e).kind) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::SYNTAX,
                                self.arena.expr_span(*e),
                                "not a statement",
                            )
                            .with_help(
                                "a `switch` statement arrow rule must be a statement expression, block `{ ... }`, or `throw`",
                            ),
                        );
                    } else {
                        let target = matches!(self.arena.expr(*e).kind, ExprKind::MethodCall(_))
                            .then_some(Type::Void);
                        let _ = self.check_expr(*e, target.as_ref());
                    }
                }
                SwitchArmBody::Throw(e, _) => {
                    let saved_inv = self.invocation_switch.take();
                    self.check_throw(*e);
                    self.invocation_switch = saved_inv;
                }
                SwitchArmBody::Block(b) => self.check_block(b),
                SwitchArmBody::Stmts(stmts) => {
                    let saved_inv = self.invocation_switch.take();
                    for &s in self.arena.stmt_list(*stmts) {
                        self.check_stmt_id(s);
                    }
                    self.invocation_switch = saved_inv;
                }
            }
            if is_classic {
                // Pattern bindings end with this group. Ordinary declarations remain in scope.
                if bindings_end > group_start {
                    self.locals.drain(group_start..bindings_end);
                }
            } else {
                self.pop_scope();
            }
        }
        if is_classic {
            self.pop_scope();
        }

        if has_default && has_unguarded_unconditional_pat {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    sw.span,
                    "switch has both an unconditional pattern and a default label",
                )
                .with_help(
                    "remove either the `default` branch or the unconditional pattern case (they overlap on all non-null values)",
                ),
            );
        }

        // JLS §14.11.2 / §15.28.1: switch expressions and enhanced switch statements must be
        // exhaustive. Legacy switch statements (char/byte/short/int/boxed/String/enum without
        // patterns or `case null`) do NOT require exhaustiveness.
        // Pattern and null labels already receive version diagnostics from the parser.
        if !sel_ty.is_error()
            && sel_ty.is_reference()
            && !has_patterns_or_null
            && !is_legacy_selector
            && !self.version.supports_pattern_switch()
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::VERSION,
                    self.arena.expr_span(sw.selector),
                    "enhanced switch selectors require source 21 or higher",
                )
                .with_help(
                    "use a traditional switch selector or compile with --release 21 or higher",
                ),
            );
        }
        let requires_exhaustiveness =
            !sel_ty.is_error() && (is_expr || has_patterns_or_null || !is_legacy_selector);
        if requires_exhaustiveness && !has_default {
            if self.is_switch_type_covered(&sel_ty, sw, &unguarded_keys, 0, &mut AHashSet::new()) {
                self.sema.exhaustive_switches.insert(sw.span);
            } else {
                let missing = self.missing_switch_cases(&sel_ty, sw, &unguarded_keys);
                let help = if missing.is_empty() {
                    "add a `default` branch or cover all remaining enum constants / sealed subtypes"
                        .to_string()
                } else {
                    let mut preview: Vec<String> =
                        missing.iter().take(6).map(|m| format!("`{m}`")).collect();
                    if missing.len() > 6 {
                        preview.push("`...`".to_string());
                    }
                    let formatted = preview.join(", ");
                    format!("add missing case(s): {formatted} (or add a `default` branch)")
                };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    sw.span,
                    if is_expr {
                        "the switch expression does not cover all possible input values"
                    } else {
                        "the switch statement does not cover all possible input values"
                    },
                )
                .with_help(help);
                if !missing.is_empty()
                    && !sw.span.file.is_synthetic()
                    && sw.span.range.end > sw.span.range.start
                {
                    let insert_off = sw.span.range.end.saturating_sub(1);
                    let arrow_style = !is_classic;
                    let mut cases_text = String::new();
                    for item in &missing {
                        if arrow_style {
                            let _ = write!(
                                cases_text,
                                "\n    case {item} -> throw new UnsupportedOperationException();"
                            );
                        } else if is_expr {
                            let _ = write!(
                                cases_text,
                                "\n    case {item}:\n        throw new UnsupportedOperationException();"
                            );
                        } else {
                            let _ = write!(cases_text, "\n    case {item}:\n        break;");
                        }
                    }
                    if !cases_text.is_empty() {
                        cases_text.push('\n');
                        diag = diag.with_suggestion(Suggestion::new(
                            Span::new(sw.span.file, TextRange::new(insert_off, insert_off)),
                            cases_text,
                            "add the missing switch cases",
                            Applicability::HasPlaceholders,
                        ));
                    }
                }
                self.diagnostics.push(diag);
            }
        }

        if let Some(prev_ctrl) = saved_control {
            self.control_frames = prev_ctrl;
        } else {
            let _ = self.control_frames.pop();
        }

        if !is_expr {
            return Type::Void;
        }
        if let Some(ctx) = self.switch_contexts.pop() {
            arm_types.extend(ctx.yield_types);
        }
        if arm_types.is_empty() {
            // Preserve the primary diagnostic on a malformed or non-exhaustive
            // switch. A trailing empty statement group is diagnosed by flow.
            let trailing_empty = sw.arms.last().is_some_and(
                |arm| matches!(&arm.body, SwitchArmBody::Stmts(stmts) if stmts.is_empty()),
            );
            if sw.arms.is_empty()
                || trailing_empty
                || self
                    .diagnostics
                    .items()
                    .iter()
                    .skip(diagnostic_start)
                    .any(|d| d.severity == crate::diagnostic::Severity::Error)
            {
                return Type::Error;
            }
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    sw.span,
                    "switch expression does not have any result expressions",
                )
                .with_help("provide an expression arm or yield a value"),
            );
            return Type::Error;
        }
        // A concrete target, including Object, converts each result independently.
        // Unconstrained inference is represented by the absence of a target.
        if let Some(exp) = expected
            && !exp.is_error()
            && *exp != Type::Void
        {
            self.switch_results.insert(sw.span, arm_types);
            return exp.clone();
        }
        self.standalone_switch_type(&arm_types)
    }

    // JLS 15.28.1 and 5.6. Promotion is a property of the entire set of results,
    // including yields. A pairwise reduction can prematurely box or widen an arm.
    fn standalone_switch_type(&self, arms: &[(ExprId, Type)]) -> Type {
        use PrimitiveKind::{Boolean, Byte, Char, Double, Float, Int, Long, Short};
        let Some((_, first)) = arms.first() else {
            return Type::Error;
        };
        if arms.iter().all(|(_, ty)| ty == first) {
            return first.clone();
        }
        let primitive = |ty: &Type| self.operand_primitive(ty);
        if arms.iter().all(|(_, ty)| primitive(ty) == Some(Boolean)) {
            return Type::Primitive(Boolean);
        }
        if arms
            .iter()
            .all(|(_, ty)| primitive(ty).is_some_and(|p| p != Boolean))
        {
            let has = |kind| arms.iter().any(|(_, ty)| primitive(ty) == Some(kind));
            for kind in [Double, Float, Long] {
                if has(kind) {
                    return Type::Primitive(kind);
                }
            }
            for kind in [Short, Byte, Char] {
                let target = Type::Primitive(kind);
                if has(kind)
                    && arms.iter().all(|(id, ty)| {
                        let source = primitive(ty);
                        source == Some(kind)
                            || matches!((kind, source), (Short, Some(Byte)))
                            || (*ty == Type::Primitive(Int)
                                && self
                                    .sema
                                    .get_const(*id)
                                    .and_then(ConstValue::as_i32)
                                    .is_some_and(|v| is_constant_narrowing_assignable(&target, v)))
                    })
                {
                    return target;
                }
            }
            return Type::Primitive(Int);
        }
        let bound = arms
            .iter()
            .map(|(_, ty)| ty.boxed())
            .reduce(|a, b| lub(self.table, &a, &b))
            .unwrap_or(Type::Error);
        if let Type::Class(ct) = bound {
            Type::Class(capture_conversion(self.table, &ct))
        } else {
            bound
        }
    }

    fn infer_record_pattern_type(&self, rec_ty: &Type, expected_ty: Option<&Type>) -> Type {
        if let Type::Class(ct) = rec_ty
            && ct.args.is_empty()
            && let Some(cls) = self.table.get_class_sym(ct.internal_name)
            && cls.kind == ClassKind::Record
            && !cls.type_params.is_empty()
            && let Some(source) =
                expected_ty.and_then(|t| type_to_class_type_in_table(self.table, t))
        {
            let default_ty = default_class_type(&cls);
            let mut inference =
                InferenceContext::new(cls.type_params.iter().map(|p| (p.name, p.upper_bound())))
                    .with_owner_filter(cls.internal_name);
            inference.constrain_return(self.table, &default_ty, &Type::Class(source));
            let open_vars: AHashSet<Symbol> = cls
                .type_params
                .iter()
                .filter(|tp| inference.is_open_var(tp.name))
                .map(|tp| tp.name)
                .collect();
            let subst = inference.resolve(self.table);
            let args: Vec<TypeArg> = cls
                .type_params
                .iter()
                .map(|tp| {
                    if open_vars.contains(&tp.name) {
                        // JLS §18.5.5: unconstrained record pattern type arguments are wildcards,
                        // keeping `case Box(String s)` checked when switching over `Object`.
                        TypeArg::Wildcard {
                            upper: None,
                            lower: None,
                        }
                    } else {
                        TypeArg::Exact(
                            subst
                                .get(&tp.name)
                                .cloned()
                                .unwrap_or_else(|| tp.upper_bound()),
                        )
                    }
                })
                .collect();
            return Type::Class(ClassType {
                internal_name: ct.internal_name,
                args: args.into(),
                is_raw: false,
                owner: ct.owner.clone(),
            });
        }
        rec_ty.clone()
    }

    fn resolve_pattern_type_silent(&mut self, tr: &TypeRef) -> Type {
        let saved_diags = self.diagnostics.items().len();
        let saved_uses = self.sema.type_uses.len();
        let t = self.with_suppressed_suggestions(|this| this.resolve_local_or_type_ref(tr));
        self.diagnostics.truncate(saved_diags);
        self.sema.type_uses.truncate(saved_uses);
        t
    }

    // After matching the outer types, a deconstruction can only dominate another
    // deconstruction whose corresponding components it dominates (JLS 14.11.1).
    fn dominates_components(&mut self, earlier: &Pattern, later: &Pattern) -> bool {
        let Pattern::Record {
            components: left, ..
        } = earlier
        else {
            return true;
        };
        let Pattern::Record {
            components: right, ..
        } = later
        else {
            return false;
        };
        left.len() == right.len()
            && left.iter().zip(right).all(|(a, b)| {
                let comp_ty = self
                    .sema
                    .pattern_component_types
                    .get(&a.span())
                    .map(|&id| self.sema.type_arena.get(id).clone());
                let ty = match b {
                    Pattern::Unnamed(_)
                    | Pattern::Type {
                        ty: TypeRef::Var(_),
                        ..
                    } => {
                        let Some(ct) = comp_ty.clone() else {
                            return false;
                        };
                        ct
                    }
                    Pattern::Type { ty, .. } => self.resolve_pattern_type_silent(ty),
                    Pattern::Record { ty, .. } => {
                        let raw = self.resolve_pattern_type_silent(ty);
                        self.infer_record_pattern_type(&raw, comp_ty.as_ref())
                    }
                };
                match a {
                    Pattern::Record { ty: ref_ty, .. } => {
                        let raw_prev = self.resolve_pattern_type_silent(ref_ty);
                        let prev = self.infer_record_pattern_type(&raw_prev, comp_ty.as_ref());
                        is_subtype(self.table, &ty, &prev) && self.dominates_components(a, b)
                    }
                    _ => self.pattern_covers_type(&ty, a),
                }
            })
    }

    fn pattern_covers_type(&mut self, target_ty: &Type, pat: &Pattern) -> bool {
        match pat {
            Pattern::Unnamed(_) => true,
            Pattern::Type { ty, .. } => {
                if matches!(ty, TypeRef::Var(_)) {
                    return true;
                }
                let pat_ty = self.resolve_pattern_type_silent(ty);
                if pat_ty.is_error() || target_ty.is_error() {
                    return true;
                }
                if target_ty.is_primitive() && pat_ty.is_primitive() {
                    return target_ty == &pat_ty;
                }
                is_subtype(self.table, target_ty, &pat_ty)
                    || is_erased_subtype(
                        self.table,
                        target_ty.internal_symbol(),
                        pat_ty.internal_symbol(),
                    ) && !matches!(&pat_ty, Type::Class(c) if !c.args.is_empty() && !c.is_raw)
            }
            Pattern::Record { ty, components, .. } => {
                let rec_ty = self.resolve_pattern_type_silent(ty);
                if rec_ty.is_error()
                    || !is_erased_subtype(
                        self.table,
                        target_ty.internal_symbol(),
                        rec_ty.internal_symbol(),
                    )
                {
                    return false;
                }
                let Type::Class(ct) = &rec_ty else {
                    return false;
                };
                let Some(cls) = self.table.get_class_sym(ct.internal_name) else {
                    return false;
                };
                if cls.record_components.len() != components.len() {
                    return false;
                }
                let subst = crate::types::hierarchy::build_type_param_subst(self.table, ct);
                cls.record_components
                    .iter()
                    .zip(components.iter())
                    .all(|(rc, sub_pat)| {
                        let comp_ty = rc.ty.substitute(&subst);
                        self.pattern_covers_type(&comp_ty, sub_pat)
                    })
            }
        }
    }

    fn is_unguarded(&self, guard: Option<ExprId>) -> bool {
        guard.is_none_or(|g| matches!(self.sema.get_const(g), Some(ConstValue::Bool(true))))
    }

    fn is_switch_type_covered(
        &mut self,
        sel_ty: &Type,
        sw: &SwitchBlock,
        unguarded_keys: &AHashSet<SwitchCaseKey>,
        depth: u8,
        covered: &mut AHashSet<Type>,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        if sel_ty.is_error() {
            return true;
        }
        match sel_ty {
            Type::TypeVar(tv) => {
                return self.is_switch_type_covered(
                    &tv.upper_bound,
                    sw,
                    unguarded_keys,
                    depth + 1,
                    covered,
                );
            }
            Type::Intersection(bounds) => {
                return bounds.iter().any(|b| {
                    self.is_switch_type_covered(b, sw, unguarded_keys, depth + 1, covered)
                });
            }
            _ => {}
        }

        // 1. Any unguarded unconditional pattern directly covers `sel_ty`
        for arm in &sw.arms {
            if !self.is_unguarded(arm.guard) {
                continue;
            }
            for label in &arm.labels {
                if let SwitchLabel::Pattern(pat) = label
                    && self.pattern_covers_type(sel_ty, pat)
                {
                    return true;
                }
            }
        }

        // 2. Boolean / java.lang.Boolean: covered if both `true` and `false` appear
        if matches!(sel_ty, Type::Primitive(PrimitiveKind::Boolean))
            || sel_ty.unboxed() == Some(PrimitiveKind::Boolean)
        {
            return unguarded_keys.contains(&SwitchCaseKey::Bool(true))
                && unguarded_keys.contains(&SwitchCaseKey::Bool(false));
        }

        let Type::Class(ct) = sel_ty else {
            return false;
        };
        let Some(cls) = self.table.get_class_sym(ct.internal_name) else {
            return false;
        };

        // 3. Enum: covered if every declared enum constant is matched
        if cls.kind == ClassKind::Enum {
            return !cls.enum_constants.is_empty()
                && cls.enum_constants.iter().all(|c| {
                    unguarded_keys
                        .contains(&SwitchCaseKey::Enum(cls.internal_name, Symbol::intern(c)))
                });
        }

        // 4. Sealed abstract class or sealed interface: covered if every compatible permitted subtype is covered
        let is_abstract_or_iface = cls.is_interface() || (cls.access_flags & 0x0400) != 0;
        if is_abstract_or_iface && !cls.permitted_subclasses.is_empty() {
            return self.all_permitted_covered(
                ct,
                sel_ty,
                &cls.permitted_subclasses,
                covered,
                |this, sub, known| {
                    this.is_switch_type_covered(sub, sw, unguarded_keys, depth + 1, known)
                },
            );
        }

        // 5. Record type: check record-pattern matrix coverage (e.g. `Pair(A, A)` + `Pair(A, B)` + ...)
        if cls.kind == ClassKind::Record && !cls.record_components.is_empty() {
            let subst = crate::types::hierarchy::build_type_param_subst(self.table, ct);
            let comp_tys: Vec<Type> = cls
                .record_components
                .iter()
                .map(|rc| rc.ty.substitute(&subst))
                .collect();
            let mut rows: Vec<Vec<Pattern>> = Vec::new();
            for arm in &sw.arms {
                if !self.is_unguarded(arm.guard) {
                    continue;
                }
                for label in &arm.labels {
                    if let SwitchLabel::Pattern(Pattern::Record { ty, components, .. }) = label
                        && components.len() == comp_tys.len()
                    {
                        let rty = self.resolve_pattern_type_silent(ty);
                        if rty.internal_symbol() == cls.internal_name {
                            rows.push(components.clone());
                        }
                    }
                }
            }
            if !rows.is_empty() {
                return self.is_record_matrix_covered(&comp_tys, &rows, 0, &mut AHashSet::new());
            }
        }

        false
    }

    /// Reuse proofs for diamond hierarchies. Each switch or record column
    /// has its own set, keyed by the fully instantiated permitted type.
    fn all_permitted_covered(
        &mut self,
        ct: &ClassType,
        ty: &Type,
        subclasses: &[String],
        covered: &mut AHashSet<Type>,
        mut check: impl FnMut(&mut Self, &Type, &mut AHashSet<Type>) -> bool,
    ) -> bool {
        for name in subclasses {
            match self.instantiate_permitted_subtype(ct, ty, name) {
                PermittedSubtype::Missing => return false,
                PermittedSubtype::Disjoint => {}
                PermittedSubtype::Instantiated(sub) => {
                    if !covered.contains(&sub) {
                        if !check(self, &sub, covered) {
                            return false;
                        }
                        covered.insert(sub);
                    }
                }
            }
        }
        true
    }

    /// Instantiate a permitted subtype `sub_name` of sealed type `sel_ct` / `sel_ty`.
    /// Returns:
    /// - `None` if `sub_name` could not be resolved,
    /// - `Some(None)` if `sub_name` is provably disjoint from parameterized `sel_ct` (skip),
    /// - `Some(Some(inst_ty))` with the instantiated subtype type.
    fn instantiate_permitted_subtype(
        &self,
        sel_ct: &ClassType,
        sel_ty: &Type,
        sub_name: &str,
    ) -> PermittedSubtype {
        #[cfg(test)]
        PERMITTED_EDGES.set(PERMITTED_EDGES.get() + 1);
        let sub_sym = Symbol::intern(sub_name);
        let Some(sub_cls) = self.table.get_class_sym(sub_sym) else {
            return PermittedSubtype::Missing;
        };
        let sub_default_ty = default_class_type_with_owner(self.table, &sub_cls);
        let sel_is_param = !sel_ct.args.is_empty() && !sel_ct.is_raw;
        // JLS §14.11.1.1: skip permitted subtypes provably disjoint from parameterized `sel_ty`
        // (e.g. `IntBox implements Box<Integer>` when switching on `Box<String>`).
        if sel_is_param
            && let Some(proj) = project_supertype(self.table, &sub_default_ty, sel_ct.internal_name)
            && proj.args.len() == sel_ct.args.len()
            && proj.args.iter().zip(sel_ct.args.iter()).any(|(pa, sa)| {
                crate::types::hierarchy::type_args_provably_distinct(self.table, pa, sa)
            })
        {
            return PermittedSubtype::Disjoint;
        }
        let sub_inst_ty = if sel_is_param && !sub_cls.type_params.is_empty() {
            let mut inf = InferenceContext::new(
                sub_cls
                    .type_params
                    .iter()
                    .map(|tp| (tp.name, tp.upper_bound())),
            )
            .with_owner_filter(sub_cls.internal_name);
            inf.constrain_return(self.table, &Type::Class(sub_default_ty.clone()), sel_ty);
            inf.incorporate_bounds(self.table);
            let solved = inf.resolve(self.table);
            if inf.has_conflicting_bounds(self.table, &solved) {
                return PermittedSubtype::Disjoint;
            }
            Type::Class(sub_default_ty.substitute(&solved))
        } else {
            Type::Class(sub_default_ty)
        };
        PermittedSubtype::Instantiated(sub_inst_ty)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Recursively decomposes record pattern matrices across type variables, intersections, and sealed hierarchies"
    )]
    fn is_record_matrix_covered(
        &mut self,
        col_tys: &[Type],
        rows: &[Vec<Pattern>],
        depth: u8,
        covered: &mut AHashSet<Type>,
    ) -> bool {
        if rows.is_empty() {
            return false;
        }
        let Some((first_ty, rest_tys)) = col_tys.split_first() else {
            return true;
        };
        // Only sealed hierarchy descent counts towards the cycle guard. Advancing
        // a column consumes a pattern and must never imply coverage of the tail.
        if depth > 64 {
            return false;
        }
        let uncond_rows: Vec<Vec<Pattern>> = rows
            .iter()
            .filter_map(|r| {
                let (head, tail) = r.split_first()?;
                self.pattern_covers_type(first_ty, head)
                    .then(|| tail.to_vec())
            })
            .collect();
        let tail_covered =
            self.is_record_matrix_covered(rest_tys, &uncond_rows, 0, &mut AHashSet::new());
        if tail_covered || uncond_rows.len() == rows.len() {
            return tail_covered;
        }
        match first_ty {
            Type::TypeVar(tv) => {
                let mut next_cols = Vec::with_capacity(1 + rest_tys.len());
                next_cols.push(tv.upper_bound.as_ref().clone());
                next_cols.extend_from_slice(rest_tys);
                return self.is_record_matrix_covered(&next_cols, rows, depth + 1, covered);
            }
            Type::Intersection(parts) => {
                return parts.iter().any(|part| {
                    let mut next_cols = Vec::with_capacity(1 + rest_tys.len());
                    next_cols.push(part.clone());
                    next_cols.extend_from_slice(rest_tys);
                    self.is_record_matrix_covered(&next_cols, rows, depth + 1, covered)
                });
            }
            Type::Class(ct) => {
                if let Some(cls) = self.table.get_class_sym(ct.internal_name) {
                    let is_abstract_or_iface =
                        cls.is_interface() || (cls.access_flags & 0x0400) != 0;
                    if is_abstract_or_iface && !cls.permitted_subclasses.is_empty() {
                        return self.all_permitted_covered(
                            ct,
                            first_ty,
                            &cls.permitted_subclasses,
                            covered,
                            |this, sub, known| {
                                let mut next_cols = Vec::with_capacity(1 + rest_tys.len());
                                next_cols.push(sub.clone());
                                next_cols.extend_from_slice(rest_tys);
                                this.is_record_matrix_covered(&next_cols, rows, depth + 1, known)
                            },
                        );
                    }
                    if cls.kind == ClassKind::Record
                        && !cls.record_components.is_empty()
                        && rows
                            .iter()
                            .any(|row| matches!(row.first(), Some(Pattern::Record { .. })))
                    {
                        let subst = crate::types::hierarchy::build_type_param_subst(self.table, ct);
                        let mut expanded_tys: Vec<Type> = cls
                            .record_components
                            .iter()
                            .map(|rc| rc.ty.substitute(&subst))
                            .collect();
                        let n_comp = expanded_tys.len();
                        expanded_tys.extend_from_slice(rest_tys);
                        let mut expanded_rows: Vec<Vec<Pattern>> = Vec::new();
                        for r in rows {
                            let Some((head, tail)) = r.split_first() else {
                                continue;
                            };
                            match head {
                                Pattern::Record { ty, components, .. }
                                    if components.len() == n_comp =>
                                {
                                    let rty = self.resolve_pattern_type_silent(ty);
                                    if rty.internal_symbol() == cls.internal_name {
                                        let mut nr = components.clone();
                                        nr.extend_from_slice(tail);
                                        expanded_rows.push(nr);
                                    }
                                }
                                p if self.pattern_covers_type(first_ty, p) => {
                                    let mut nr = vec![Pattern::Unnamed(p.span()); n_comp];
                                    nr.extend_from_slice(tail);
                                    expanded_rows.push(nr);
                                }
                                _ => {}
                            }
                        }
                        return self.is_record_matrix_covered(
                            &expanded_tys,
                            &expanded_rows,
                            0,
                            &mut AHashSet::new(),
                        );
                    }
                }
            }
            _ => {}
        }
        false
    }

    // Both calls and references need invokespecial to execute on the lexical owner.
    fn register_super_accessor(
        &mut self,
        expr_id: ExprId,
        qualifier: &crate::ast::QualifiedName,
        owner: &str,
        name: &str,
        descriptor: &str,
        owner_is_interface: bool,
    ) {
        let Some(enclosing) = self.resolve_qualified_type_name(qualifier) else {
            return;
        };
        if enclosing == self.current_class
            || self
                .table
                .get_class(&enclosing)
                .is_some_and(|c| c.is_interface())
        {
            return;
        }
        let Some((param_types, return_type)) = Type::parse_method_descriptor_direct(descriptor)
        else {
            return;
        };
        let base = format!("access$super${}${name}", owner.replace(['/', '$'], "_"));
        let mut acc_desc = descriptor.to_owned();
        acc_desc.insert_str(1, &format!("L{enclosing};"));
        let entry = self
            .sema
            .super_accessors
            .entry(enclosing.clone())
            .or_default();
        let acc_name = if let Some(existing) = entry.iter().find(|a| {
            a.target_owner == owner && a.target_name == name && a.target_descriptor == descriptor
        }) {
            existing.accessor_name.clone()
        } else {
            let cls = self.table.get_class(&enclosing);
            let mut acc_name = base.clone();
            let mut suffix = 0usize;
            while cls.as_ref().is_some_and(|cls| {
                cls.methods
                    .iter()
                    .any(|m| m.name.as_str() == acc_name && m.descriptor.as_str() == acc_desc)
            }) || entry
                .iter()
                .any(|a| a.accessor_name == acc_name && a.accessor_descriptor == acc_desc)
            {
                suffix += 1;
                acc_name = format!("{base}${suffix}");
            }
            entry.push(crate::sema::env::SuperAccessor {
                accessor_name: acc_name.clone(),
                accessor_descriptor: acc_desc.clone(),
                target_owner: owner.to_owned(),
                target_name: name.to_owned(),
                target_descriptor: descriptor.to_owned(),
                target_is_interface: owner_is_interface,
                param_types,
                return_type,
            });
            acc_name
        };
        self.sema
            .super_accessor_calls
            .insert(expr_id, (enclosing, acc_name, acc_desc));
    }

    fn reject_abstract_super(&mut self, span: Span, name: Symbol) {
        self.diagnostics.push(Diagnostic::error(
            DiagnosticCode::ACCESS,
            span,
            format!("abstract method {name} cannot be accessed directly"),
        ));
    }

    fn check_receiver(&mut self, expr: &Expr, target: &str, is_super: bool) {
        let mut cur = self.table.get_class(&self.current_class);
        let mut found = false;
        while let Some(c) = cur {
            if c.internal_name.as_str() == target {
                found = true;
                break;
            }
            if is_super
                && c.internal_name.as_str() == self.current_class
                && c.interfaces
                    .iter()
                    .any(|i| i.internal_symbol().as_str() == target)
            {
                let interface = Symbol::intern(target);
                if c.interfaces.iter().chain(&c.super_class).any(|parent| {
                    let name = parent.internal_symbol();
                    name != interface && is_erased_subtype(self.table, name, interface)
                }) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::ACCESS,
                        expr.span,
                        format!("bad type qualifier {target} in default super call"),
                    ));
                }
                found = true;
                break;
            }
            if !c.is_inner_class() || c.is_in_static_context {
                break;
            }
            cur = c
                .enclosing_class
                .and_then(|name| self.table.get_class_sym(name));
        }
        let initializing = self.early_target.is_some_and(|id| {
            matches!(self.arena.expr(id).kind, ExprKind::FieldAccess { receiver, .. } if receiver == expr.id)
        });
        if !found
            || self.in_static_context
            || self
                .early_enclosing
                .iter()
                .any(|name| name.as_str() == target)
            || self.early && (is_super || !initializing && target == self.current_class)
        {
            let is_static_this = self.in_static_context && !is_super;
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    expr.span,
                    if is_static_this {
                        "non-static variable this cannot be referenced from a static context"
                    } else {
                        "no enclosing instance is available in this context"
                    },
                )
                .with_help(if is_static_this {
                    "remove `static` from the enclosing method, or create an instance to access instance members"
                } else {
                    "access this member from a non-static context after superclass construction completes"
                }),
            );
        }
    }

    fn check_expr(&mut self, expr_id: ExprId, expected: Option<&Type>) -> Type {
        #[cfg(not(target_family = "wasm"))]
        {
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
                self.check_expr_inner(expr_id, expected, false)
            })
        }
        #[cfg(target_family = "wasm")]
        {
            self.check_expr_inner(expr_id, expected, false)
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "full Java expression type-checking dispatch with package-prefix gating"
    )]
    fn check_expr_inner(
        &mut self,
        expr_id: ExprId,
        expected: Option<&Type>,
        allow_package: bool,
    ) -> Type {
        let expr = self.arena.expr(expr_id);
        let ty = match &expr.kind {
            ExprKind::Error => Type::Error,
            ExprKind::Literal(lit) => self.check_literal(*lit, expr),
            ExprKind::Paren(inner) => {
                let t = self.check_expr(*inner, expected);
                if let Some(c) = self.sema.get_const(*inner).cloned() {
                    self.sema.set_const(expr.id, c);
                }
                t
            }
            ExprKind::This(qual) => {
                if qual.is_none() {
                    self.check_receiver(expr, &self.current_class.clone(), false);
                }
                if let Some(qn) = qual {
                    let target = self.resolve_qualified_type_name(qn).unwrap_or_default();
                    self.check_receiver(expr, &target, false);
                    self.table.get_class(&target).map_or_else(
                        || Type::class(target),
                        |c| Type::Class(default_class_type_with_owner(self.table, &c)),
                    )
                } else if let Some(inferred_super) =
                    self.anon_diamond_supers.get(&self.current_class).cloned()
                {
                    // Diamond/qualified anonymous class: place `inferred_super` first so generic
                    // supertypes take priority over the raw Phase-2c placeholder shell!
                    Type::Intersection(Arc::from([
                        inferred_super,
                        Type::class(self.current_class.as_str()),
                    ]))
                } else {
                    self.table.get_class(&self.current_class).map_or_else(
                        || Type::class(self.current_class.clone()),
                        |c| Type::Class(default_class_type_with_owner(self.table, &c)),
                    )
                }
            }
            ExprKind::Super(qual) => {
                let target = if let Some(qn) = qual {
                    self.resolve_qualified_type_name(qn).unwrap_or_default()
                } else {
                    self.current_class.clone()
                };
                // JLS §15.12.1: `Interface.super` targets default methods of that superinterface itself,
                // projected with the current class's generic type arguments (e.g. `Deque.super.reversed()` -> `Deque<E>`).
                self.check_receiver(expr, &target, true);
                if qual.is_some()
                    && let Some(cls) = self.table.get_class(&target)
                    && cls.is_interface()
                {
                    let projected = self.table.get_class(&self.current_class).and_then(|cur| {
                        let cur_ct = default_class_type_with_owner(self.table, &cur);
                        project_supertype(self.table, &cur_ct, cls.internal_name)
                    });
                    Type::Class(projected.unwrap_or_else(|| ClassType::simple(target)))
                } else if qual.is_none()
                    && let Some(inferred_super) =
                        self.anon_diamond_supers.get(&self.current_class).cloned()
                {
                    inferred_super
                } else {
                    self.table
                        .get_class(&target)
                        .and_then(|c| c.super_class.clone())
                        .unwrap_or_else(Type::object)
                }
            }
            ExprKind::ClassLiteral(ty_ref) => {
                // JLS §15.8.2: class literals cannot select from parameterized types or type variables.
                let mut inner_ref = ty_ref.as_ref();
                while let TypeRef::Array { element, .. } = inner_ref {
                    inner_ref = element;
                }
                if let TypeRef::Named { segments, .. } = inner_ref
                    && segments.iter().any(|seg| seg.type_args.is_some())
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            "cannot select from parameterized type",
                        )
                        .with_help(
                            "use the raw type in a `.class` literal (for example, `List.class` instead of `List<String>.class`)",
                        ),
                    );
                }
                let target = self.resolve_local_or_type_ref(ty_ref);
                let mut inner_ty = &target;
                while let Type::Array(elem) = inner_ty {
                    inner_ty = elem;
                }
                if matches!(inner_ty, Type::TypeVar(_)) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            "cannot select from a type variable",
                        )
                        .with_help(
                            "type variables are erased at runtime and have no `.class` literal; pass a `Class<T>` parameter instead",
                        ),
                    );
                }
                let boxed_or_void = if target == Type::Void {
                    Type::class("java/lang/Void")
                } else {
                    target.boxed()
                };
                Type::class_of(&boxed_or_void)
            }
            ExprKind::Ident(ident) => self.check_ident(expr, &ident.name, allow_package, expected),
            ExprKind::FieldAccess { receiver, name } => {
                self.check_field_access(expr, *receiver, &name.name, name.span, allow_package)
            }
            ExprKind::MethodCall(id) => {
                let mc = self.arena.method_call(*id);
                let enclosing = self.unconstrained_call.take();
                let ty = self.check_method_call(
                    expr,
                    mc.receiver,
                    &mc.type_args,
                    &mc.name.name,
                    mc.name.span,
                    self.arena.expr_list(mc.args),
                    expected,
                );
                if self.unconstrained_call == Some(mc.name.span) {
                    self.poly_inferred_exprs.insert(expr.id);
                }
                self.unconstrained_call = enclosing;
                ty
            }
            ExprKind::NewClass(nc) => self.check_new_class(
                expr,
                nc.qualifier,
                &nc.constructor_type_args,
                &nc.ty,
                self.arena.expr_list(nc.args),
                nc.anonymous_body.as_deref(),
                expected,
            ),
            ExprKind::NewArray(na) => {
                // Dimension annotations apply to separate array levels. The
                // dimensions themselves are accounted for below via na.dims.
                let mut element_type = &na.element_type;
                while let TypeRef::Array {
                    element,
                    annotations,
                    ..
                } = element_type
                {
                    self.check_annotations_for_target(annotations, "TYPE_USE");
                    element_type = element;
                }
                let base = self.resolve_local_or_type_ref(element_type);
                if is_unchecked_cast_target(&base) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            "generic array creation",
                        )
                        .with_help(
                            "use a collection such as `ArrayList<...>` instead of a generic array, or allocate a raw/wildcard array",
                        ),
                    );
                }
                for &dim in na.dims.iter().flatten() {
                    let dt = self.check_expr(dim, Some(&Type::Primitive(PrimitiveKind::Int)));
                    if !dt.is_error()
                        && !self.assignment_conversion(&Type::Primitive(PrimitiveKind::Int), &dt)
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                self.arena.expr_span(dim),
                                format!("incompatible types: {dt} cannot be converted to int"),
                            )
                            .with_help(
                                "array dimensions must have type `int` (or `byte`/`short`/`char`)",
                            ),
                        );
                    }
                }
                let mut arr_ty = base;
                for _ in 0..na.dims.len() {
                    arr_ty = Type::Array(Arc::new(arr_ty));
                }
                if let Some(init) = na.initializer {
                    let elem_expected = match &arr_ty {
                        Type::Array(e) => Some(e.as_ref()),
                        _ => None,
                    };
                    for &el in self.arena.expr_list(init.elements) {
                        let et = self.check_expr(el, elem_expected);
                        if let Some(exp) = elem_expected {
                            self.check_assignable(exp, &et, el);
                        }
                    }
                }
                arr_ty
            }
            ExprKind::ArrayInit(init) => {
                if !matches!(expected, Some(Type::Array(_) | Type::Error)) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            "array initializer requires an array type",
                        )
                        .with_help(
                            "use `new Type[] { ... }` or assign the initializer to an array variable",
                        ),
                    );
                    return Type::Error;
                }
                let elem_expected = match expected {
                    Some(Type::Array(e)) => Some(e.as_ref()),
                    _ => None,
                };
                for &el in self.arena.expr_list(init.elements) {
                    let et = self.check_expr(el, elem_expected);
                    if let Some(exp) = elem_expected {
                        self.check_assignable(exp, &et, el);
                    }
                }
                expected
                    .cloned()
                    .unwrap_or_else(|| Type::Array(Arc::new(Type::object())))
            }
            ExprKind::ArrayAccess { array, index } => {
                let arr_ty = self.check_expr(*array, None);
                let idx_ty = self.check_expr(*index, Some(&Type::Primitive(PrimitiveKind::Int)));
                if !idx_ty.is_error()
                    && !self.assignment_conversion(&Type::Primitive(PrimitiveKind::Int), &idx_ty)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(*index),
                            format!("incompatible types: {idx_ty} cannot be converted to int"),
                        )
                        .with_help("array indices must have type `int` (or `byte`/`short`/`char`)"),
                    );
                }
                match arr_ty {
                    Type::Array(elem) => elem.as_ref().clone(),
                    Type::Error => Type::Error,
                    other => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                self.arena.expr_span(*array),
                                format!("array required, but {other} found"),
                            )
                            .with_help(
                                "indexing with `[...]` only works on arrays (for `List`/`Map`, use `.get(...)`)",
                            ),
                        );
                        Type::Error
                    }
                }
            }
            ExprKind::Cast { ty, expr: inner } => {
                let target = self.resolve_local_or_type_ref(ty);
                if let Type::Intersection(bounds) = &target {
                    let intersection = crate::sema::env::TypeParamSymbol {
                        name: Symbol::EMPTY,
                        bounds: bounds.to_vec(),
                        span: ty.span(),
                    };
                    let package = self
                        .table
                        .get_class(&self.current_class)
                        .map_or(Symbol::EMPTY, |cls| cls.package);
                    super::hierarchy_check::check_type_parameter_bounds(
                        std::slice::from_ref(&intersection),
                        package,
                        self.table,
                        self.diagnostics,
                    );
                }
                self.check_raw_type_warning(ty, &target);
                // JLS §5.5: a casting context provides a target type only to lambda/method-ref
                // (or conditional/switch/paren wrapping them), NOT standalone generic calls like
                // `(List<E>) List.of(coll.toArray())` or `(Collection<E>) Arrays.asList(a)`!
                let cast_expected = is_cast_poly_expr(self.arena, *inner).then_some(&target);
                let saved = self.cast_target.replace((
                    strip_parens(self.arena, *inner),
                    target.clone(),
                    false,
                ));
                let src = self.check_expr(*inner, cast_expected);
                let supplies_target =
                    cast_expected.is_some() || matches!(self.cast_target, Some((_, _, true)));
                self.cast_target = saved;
                if !target.is_error()
                    && !src.is_error()
                    && ((!self.version.supports_generics()
                        && target.is_primitive() != src.is_primitive())
                        || !is_castable(self.table, &target, &src))
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("incompatible types: {src} cannot be converted to {target}"),
                        )
                        .with_help(incompatible_types_help(&target, &src, false)),
                    );
                } else if self.lint_enabled && !target.is_error() && !src.is_error() {
                    if src == target {
                        if !supplies_target && self.is_lint_active("cast") {
                            let inner_span = self.arena.expr_span(*inner);
                            let mut diag = Diagnostic::warning(
                                Some("cast"),
                                expr.span,
                                format!("redundant cast to {target}"),
                            )
                            .with_help("remove the redundant cast");
                            if expr.span.file == inner_span.file
                                && !expr.span.file.is_synthetic()
                                && inner_span.range.start > expr.span.range.start
                            {
                                let is_ident_byte =
                                    |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
                                let needs_space = expr.span.range.start > 0
                                    && self
                                        .source
                                        .as_bytes()
                                        .get(expr.span.range.start as usize - 1)
                                        .copied()
                                        .is_some_and(is_ident_byte)
                                    && self
                                        .source
                                        .as_bytes()
                                        .get(inner_span.range.start as usize)
                                        .copied()
                                        .is_some_and(is_ident_byte);
                                diag = diag.with_suggestion(Suggestion::new(
                                    Span::new(
                                        expr.span.file,
                                        TextRange::new(
                                            expr.span.range.start,
                                            inner_span.range.start,
                                        ),
                                    ),
                                    if needs_space { " " } else { "" },
                                    format!("remove redundant cast to `{target}`"),
                                    Applicability::MachineApplicable,
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                    } else if !is_subtype(self.table, &src, &target)
                        && is_unchecked_cast_target(&target)
                        && !is_checked_instanceof(self.table, &src, &target)
                    {
                        self.emit_lint_warning(
                            "unchecked",
                            expr.span,
                            format!("unchecked cast: {src} cannot be safely cast to {target}"),
                        );
                    }
                }
                if let Some(casted) = self
                    .sema
                    .get_const(*inner)
                    .and_then(|cv| cv.for_declaration(&target))
                {
                    self.sema.set_const(expr.id, casted);
                }
                target
            }
            ExprKind::InstanceOf(io) => {
                let src = self.check_expr(io.expr, None);
                let target = match &io.check {
                    InstanceOfCheck::Type(t) => self.resolve_local_or_type_ref(t),
                    InstanceOfCheck::Pattern(pat) => {
                        let t = match pat {
                            Pattern::Type { ty, .. } | Pattern::Record { ty, .. } => {
                                self.resolve_local_or_type_ref(ty)
                            }
                            Pattern::Unnamed(_) => Type::object(),
                        };
                        if matches!(pat, Pattern::Record { .. }) {
                            self.push_scope();
                            self.bind_pattern(pat, Some(&src), true);
                            self.pop_scope();
                        } else if let Pattern::Type {
                            modifiers,
                            ty,
                            name,
                            ..
                        } = pat
                        {
                            // A standalone test need never introduce a flow binding,
                            // but must still validate annotations and local name collisions (JLS §6.3.1 / §6.4).
                            self.check_typed_annotations(
                                &modifiers.annotations,
                                "LOCAL_VARIABLE",
                                ty,
                                0,
                            );
                            if let Some(id) = name
                                && !(id.name == "_" && self.version.supports_unnamed_variables())
                                && id.name != "<error>"
                                && let Some(prev_span) = self
                                    .locals
                                    .iter()
                                    .rev()
                                    .find(|b| b.name == id.name)
                                    .map(|b| b.decl_span)
                            {
                                let mut diag = Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    id.span,
                                    format!("variable {} is already defined in this scope", id.name),
                                )
                                .with_help(
                                    "rename this pattern variable or remove the duplicate declaration",
                                );
                                if !prev_span.file.is_synthetic() {
                                    diag = diag.with_label(Label::secondary(
                                        prev_span,
                                        format!("previous definition of `{}` here", id.name),
                                    ));
                                }
                                self.diagnostics.push(diag);
                            }
                        }
                        t
                    }
                };
                if self.version < SourceVersion::Java16 && is_unchecked_cast_target(&target) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::VERSION,
                        expr.span,
                        "non-reifiable instanceof tests require source 16 or higher",
                    ));
                } else if (SourceVersion::Java16..SourceVersion::Java21).contains(&self.version)
                    && matches!(io.check, InstanceOfCheck::Pattern(Pattern::Type { .. }))
                    && !src.is_error()
                    && !target.is_error()
                    && is_subtype(self.table, &src, &target)
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::VERSION,
                        expr.span,
                        "unconditional patterns in instanceof require source 21 or higher",
                    ));
                } else if !self.valid_reference_pattern(&src, &target) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("incompatible types: {src} cannot be converted to {target}"),
                        )
                        .with_help(if src.is_primitive() || target.is_primitive() {
                            "`instanceof` requires reference types".to_string()
                        } else {
                            format!(
                                "an expression of type `{src}` can never be an instance of `{target}`"
                            )
                        }),
                    );
                }
                Type::Primitive(PrimitiveKind::Boolean)
            }
            ExprKind::Unary { op, expr: inner } => self.check_unary(expr, *op, *inner),
            ExprKind::Binary { op, left, right } => self.check_binary(expr, *op, *left, *right),
            ExprKind::Assign { op, target, value } => {
                self.check_assign(expr.span, *op, *target, *value)
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                let ct = self.check_expr(*cond, Some(&Type::Primitive(PrimitiveKind::Boolean)));
                self.check_boolean(&ct, self.arena.expr_span(*cond));
                self.push_scope();
                self.bind_condition_patterns(*cond);
                let mut tt = self.check_value_expr(*then_expr, expected);
                self.pop_scope();
                self.push_scope();
                self.bind_false_condition_patterns(*cond);
                let mut et = self.check_value_expr(*else_expr, expected);
                self.pop_scope();
                if expected.is_some() && !self.switch_results.is_empty() {
                    self.classify_switch_operands(*then_expr, &mut tt, *else_expr, &mut et);
                }
                // JLS §15.25.1 / §15.25.2: Boolean and numeric conditional expressions (including unboxing + constant narrowing).
                let unboxed_t = self.operand_primitive(&tt);
                let unboxed_e = self.operand_primitive(&et);
                // JLS 15.25: classify an invocation using the chosen method's
                // return type before substituting its method type arguments.
                // In a poly reference conditional each arm converts directly
                // to the target, even when inference produced a numeric wrapper.
                let poly_target = expected.filter(|target| {
                    target.is_reference()
                        && unboxed_t.is_some()
                        && unboxed_e.is_some()
                        && (self.returns_method_variable(*then_expr)
                            || self.returns_method_variable(*else_expr))
                        && self.assignment_conversion(target, &tt)
                        && self.assignment_conversion(target, &et)
                });
                let res = if !self.version.supports_generics()
                    && (tt.is_primitive() != et.is_primitive()
                        || tt.is_primitive()
                            && et.is_primitive()
                            && matches!(tt, Type::Primitive(PrimitiveKind::Boolean))
                                != matches!(et, Type::Primitive(PrimitiveKind::Boolean)))
                    && !tt.is_error()
                    && !et.is_error()
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("incompatible conditional operand types: {tt}, {et}"),
                    ));
                    Type::Error
                } else if let Some(target) = poly_target {
                    target.clone()
                } else if tt == et {
                    tt
                } else if let Some(kind) = unboxed_t
                    && unboxed_e == Some(kind)
                    && (tt.is_primitive() || et.is_primitive())
                {
                    Type::Primitive(kind)
                } else if let (Some(pt), Some(pe)) = (unboxed_t, unboxed_e)
                    && Type::Primitive(pt).is_numeric()
                    && Type::Primitive(pe).is_numeric()
                {
                    if matches!(
                        (pt, pe),
                        (
                            PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char,
                            PrimitiveKind::Int
                        )
                    ) && et.is_primitive()
                        && self
                            .sema
                            .get_const(*else_expr)
                            .and_then(ConstValue::as_i32)
                            .is_some_and(|v| {
                                is_constant_narrowing_assignable(&Type::Primitive(pt), v)
                            })
                    {
                        Type::Primitive(pt)
                    } else if matches!(
                        (pe, pt),
                        (
                            PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char,
                            PrimitiveKind::Int
                        )
                    ) && tt.is_primitive()
                        && self
                            .sema
                            .get_const(*then_expr)
                            .and_then(ConstValue::as_i32)
                            .is_some_and(|v| {
                                is_constant_narrowing_assignable(&Type::Primitive(pe), v)
                            })
                    {
                        Type::Primitive(pe)
                    } else if matches!(
                        (pt, pe),
                        (PrimitiveKind::Byte, PrimitiveKind::Short)
                            | (PrimitiveKind::Short, PrimitiveKind::Byte)
                    ) {
                        Type::Primitive(PrimitiveKind::Short)
                    } else {
                        Type::Primitive(binary_numeric_promotion(pt, pe))
                    }
                } else if expected.is_some()
                    && self
                        .poly_inferred_exprs
                        .contains(&strip_parens(self.arena, *then_expr))
                    && !self
                        .poly_inferred_exprs
                        .contains(&strip_parens(self.arena, *else_expr))
                    && is_erased_compatible(self.table, &tt, &et)
                {
                    // JLS §15.25.3: e.g. `cond ? Optional.empty() : Optional.of(m)` -> `Optional<M>`!
                    et
                } else if expected.is_some()
                    && self
                        .poly_inferred_exprs
                        .contains(&strip_parens(self.arena, *else_expr))
                    && !self
                        .poly_inferred_exprs
                        .contains(&strip_parens(self.arena, *then_expr))
                    && is_erased_compatible(self.table, &et, &tt)
                {
                    tt
                } else {
                    lub(self.table, &tt.boxed(), &et.boxed())
                };
                if let Some(ConstValue::Bool(b)) = self.sema.get_const(*cond).cloned()
                    && self.sema.get_const(*then_expr).is_some()
                    && self.sema.get_const(*else_expr).is_some()
                    && let Some(selected_cv) = self
                        .sema
                        .get_const(if b { *then_expr } else { *else_expr })
                        .cloned()
                {
                    // JLS §15.29: only primitive and String conditionals are constant expressions,
                    // and the folded constant must adopt the conditional's promoted result type.
                    match &res {
                        Type::Primitive(pk) => {
                            if let Some(promoted) = selected_cv.cast_to_primitive(*pk) {
                                self.sema.set_const(expr.id, promoted);
                            }
                        }
                        t if t.is_string() => {
                            if matches!(selected_cv, ConstValue::String(_)) {
                                self.sema.set_const(expr.id, selected_cv);
                            }
                        }
                        _ => {}
                    }
                }
                res
            }
            ExprKind::Switch(sw) => self.check_switch(sw, true, expected),
            ExprKind::Lambda(lam) => self.check_lambda(expr, &lam.params, &lam.body, expected),
            ExprKind::MethodRef(mr) => self.check_method_ref(
                expr,
                &mr.receiver,
                &mr.type_args,
                &mr.name.name,
                mr.name.span,
                expected,
            ),
        };

        // JLS 8.9.2 applies to qualified and unqualified references, including
        // instance initialization in a constant-specific class body.
        if matches!(
            self.member_context,
            MemberContext::Constructor
                | MemberContext::InstanceInit
                | MemberContext::FieldInit { is_static: false }
        ) && let Some(Resolution::Field {
            owner,
            name,
            is_static: true,
            ..
        }) = self.sema.get_resolution(expr.id)
        {
            let decl_owner = self.sema.field_declaration_owner(expr.id, *owner);
            if let Some(declaring) = self.table.get_class_sym(decl_owner)
                && declaring.kind == ClassKind::Enum
                && declaring
                    .find_field(*name)
                    .is_some_and(|f| f.const_value.is_none())
                && is_erased_subtype(self.table, Symbol::intern(&self.current_class), decl_owner)
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    expr.span,
                    "illegal reference to static field from initializer",
                ));
            }
        }
        if self.early
            && let Some(Resolution::Field {
                is_static: false,
                name,
                owner,
                ..
            }) = self.sema.get_resolution(expr.id)
            && is_erased_subtype(self.table, Symbol::intern(&self.current_class), *owner)
            && (matches!(expr.kind, ExprKind::Ident(_))
                || matches!(expr.kind, ExprKind::FieldAccess { receiver, .. }
                    if matches!(self.arena.expr(receiver).kind, ExprKind::This(_))
                        && self.sema.get_type(receiver).internal_symbol() == self.current_class))
            && !(self.early_target == Some(expr.id)
                && self.table.get_class(&self.current_class).is_some_and(|c| {
                    c.fields
                        .iter()
                        .any(|f| f.name == *name && !f.has_initializer)
                }))
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    expr.span,
                    "cannot access instance field before superclass construction",
                )
                .with_help(
                    "move this field access after `super(...)` / `this(...)` (only uninitialized fields may be assigned beforehand)",
                ),
            );
        }
        if !allow_package && matches!(self.sema.get_resolution(expr.id), Some(Resolution::Type(_)))
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "type name cannot be used as a value",
                )
                .with_help(
                    "append `.class` for a class literal, `new Type(...)` to construct an instance, or `.member` to access a static member",
                ),
            );
            return Type::Error;
        }
        self.sema.set_type(expr.id, ty.clone());
        ty
    }

    fn check_literal(&mut self, lit: Literal, expr: &Expr) -> Type {
        match lit {
            Literal::Int(v) => {
                self.sema.set_const(expr.id, ConstValue::Int(v));
                Type::Primitive(PrimitiveKind::Int)
            }
            Literal::Long(v) => {
                self.sema.set_const(expr.id, ConstValue::Long(v));
                Type::Primitive(PrimitiveKind::Long)
            }
            Literal::NegOnlyIntMin(raw) => {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("integer number too large: {raw}"),
                    )
                    .with_help("append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)"),
                );
                Type::Primitive(PrimitiveKind::Int)
            }
            Literal::NegOnlyLongMin(raw) => {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("integer number too large: {raw}"),
                    )
                    .with_help("`long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)"),
                );
                Type::Primitive(PrimitiveKind::Long)
            }
            Literal::InvalidInt { raw, is_long } => {
                if is_long {
                    let msg = parse_long_literal(raw.as_str(), false)
                        .err()
                        .unwrap_or_else(|| format!("integer number too large: {raw}"));
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, expr.span, msg)
                            .with_help("`long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)"),
                    );
                    Type::Primitive(PrimitiveKind::Long)
                } else {
                    let msg = parse_int_literal(raw.as_str(), false)
                        .err()
                        .unwrap_or_else(|| format!("integer number too large: {raw}"));
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, expr.span, msg)
                            .with_help("append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)"),
                    );
                    Type::Primitive(PrimitiveKind::Int)
                }
            }
            Literal::Float(bits) => {
                self.sema
                    .set_const(expr.id, ConstValue::Float(f32::from_bits(bits)));
                Type::Primitive(PrimitiveKind::Float)
            }
            Literal::Double(bits) => {
                self.sema
                    .set_const(expr.id, ConstValue::Double(f64::from_bits(bits)));
                Type::Primitive(PrimitiveKind::Double)
            }
            Literal::InvalidFloat { raw, is_float } => {
                if let Err(msg) = parse_float_or_double(raw.as_str(), is_float) {
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, expr.span, msg).with_help(
                            if is_float {
                                "use a `double` literal (remove the `f` suffix) or a value within `Float` range"
                            } else {
                                "check the magnitude of the floating-point literal (or use `BigDecimal`)"
                            },
                        ),
                    );
                }
                Type::Primitive(if is_float {
                    PrimitiveKind::Float
                } else {
                    PrimitiveKind::Double
                })
            }
            Literal::Char(c) => {
                self.sema.set_const(expr.id, ConstValue::Char(c));
                Type::Primitive(PrimitiveKind::Char)
            }
            Literal::String(id) => {
                self.sema
                    .set_const(expr.id, ConstValue::String(self.arena.string(id).to_vec()));
                Type::string()
            }
            Literal::Bool(b) => {
                self.sema.set_const(expr.id, ConstValue::Bool(b));
                Type::Primitive(PrimitiveKind::Boolean)
            }
            Literal::Null => Type::Null,
        }
    }

    fn field_for_use(
        &mut self,
        owner: &ClassType,
        name: &str,
        span: Span,
        is_super: bool,
    ) -> Result<Option<(crate::sema::FieldSymbol, Type)>, ()> {
        self.table
            .lookup_field_inner(
                owner,
                Symbol::intern(name),
                Some(&self.current_class),
                is_super,
            )
            .inspect_err(|()| {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::UNRESOLVED,
                    span,
                    format!("reference to {name} is ambiguous"),
                ));
            })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Resolves identifier across locals, class/enclosing fields, static imports, types, and packages per JLS §6.5"
    )]
    fn check_ident(
        &mut self,
        expr: &Expr,
        name: &str,
        allow_package: bool,
        expected: Option<&Type>,
    ) -> Type {
        if name == "<error>" {
            return Type::Error;
        }
        // 1. Local variable / parameter declared in the current method/constructor/block (JLS §6.5.6.1)
        if let Some(binding) = self.lookup_own_local(name).cloned() {
            if self.initializing_vars.contains(&binding.decl_span) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!(
                            "cannot infer type for local variable {name}: cannot use '{name}' on variable with initializer"
                        ),
                    )
                    .with_help(format!(
                        "specify an explicit type for `{name}` or remove the self-reference from its initializer"
                    )),
                );
                return Type::Error;
            }
            if let Some(cv) = binding.const_val {
                self.sema.set_const(expr.id, cv);
            }
            self.sema.set_resolution(
                expr.id,
                Resolution::Local {
                    name: binding.name,
                    ty: binding.ty.clone(),
                    decl_span: binding.decl_span,
                },
            );
            return binding.ty;
        }

        // 2. Field in current class and its supertypes (shadows enclosing method's locals!)
        if let Some(cls) = self.table.get_class(&self.current_class) {
            let ct = default_class_type_with_owner(self.table, &cls);
            let own_field = cls.find_field(Symbol::intern(name)).is_some();
            let found = if !own_field
                && let Some(Type::Class(inferred_super)) =
                    self.anon_diamond_supers.get(&self.current_class).cloned()
            {
                let Ok(f) = self.field_for_use(&inferred_super, name, expr.span, false) else {
                    return Type::Error;
                };
                if f.is_some() {
                    f
                } else {
                    let Ok(f2) = self.field_for_use(&ct, name, expr.span, false) else {
                        return Type::Error;
                    };
                    f2
                }
            } else {
                let Ok(f) = self.field_for_use(&ct, name, expr.span, false) else {
                    return Type::Error;
                };
                f
            };
            if let Some((field, ty)) = found {
                // JLS 8.3.3 restricts simple names in initializers of the same kind.
                let initializing = self.initializing_static;
                if initializing == Some(field.is_static())
                    && field.owner == cls.internal_name
                    && self.early_target != Some(expr.id)
                    && field.span.file == expr.span.file
                    && (field.span.range.start > expr.span.range.start
                        || self.field_initializer == Some(field.span))
                {
                    let message = if self.field_initializer == Some(field.span) {
                        "self-reference in initializer"
                    } else {
                        "illegal forward reference"
                    };
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        expr.span,
                        message,
                    ));
                }
                if !field.is_static() && self.in_static_context {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            expr.span,
                            format!(
                                "non-static variable {name} cannot be referenced from a static context"
                            ),
                        )
                        .with_help(format!(
                            "declare `{name}` as `static`, or access it through an instance"
                        )),
                    );
                }
                let is_static = field.is_static();
                if field.deprecated && !self.in_deprecated_decl {
                    self.emit_lint_warning(
                        "deprecation",
                        expr.span,
                        format!(
                            "{} in {} has been deprecated",
                            field.name,
                            field.owner.replace(['/', '$'], ".")
                        ),
                    );
                }
                let owner =
                    self.symbolic_owner(field.owner, cls.internal_name, || field.is_protected());
                if (field.is_static() || !self.in_static_context)
                    && let Some(cv) = field.const_value
                {
                    self.sema.set_const(expr.id, cv);
                }
                self.sema.set_field_resolution(
                    expr.id,
                    field.owner,
                    Resolution::Field {
                        owner,
                        name: field.name,
                        is_static,
                        ty: ty.clone(),
                        descriptor: Symbol::intern(&field.ty.descriptor()),
                        decl_span: field.span,
                    },
                );
                return ty;
            }
        }

        // Walk out in lexical order. Each class's fields precede the locals
        // captured at its declaration, which precede the next class's fields.
        let captured = self.lookup_enclosing_local(name).cloned();
        let mut cur = self.table.get_class(&self.current_class);
        let mut static_context = self.in_static_context;
        while let Some(inner) = cur {
            if let Some(binding) = &captured
                && binding.capturing_class == inner.internal_name
            {
                if self.initializing_vars.contains(&binding.decl_span) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!(
                                "cannot infer type for local variable {name}: cannot use '{name}' on variable with initializer"
                            ),
                        )
                        .with_help(format!(
                            "specify an explicit type for `{name}` or remove the self-reference from its initializer"
                        )),
                    );
                    return Type::Error;
                }
                if static_context || inner.kind != ClassKind::Class {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::ACCESS,
                        expr.span,
                        format!(
                            "non-static variable {name} cannot be referenced from a static context"
                        ),
                    ));
                }
                if let Some(cv) = &binding.const_val {
                    self.sema.set_const(expr.id, cv.clone());
                }
                self.sema.set_resolution(
                    expr.id,
                    Resolution::Local {
                        name: binding.name,
                        ty: binding.ty.clone(),
                        decl_span: binding.decl_span,
                    },
                );
                return binding.ty.clone();
            }
            static_context |= !inner.needs_outer_this();
            let Some(cls_sym) = inner.enclosing_class else {
                break;
            };
            let ct = self.table.get_class_sym(cls_sym).map_or_else(
                || ClassType::simple_sym(cls_sym),
                |c| default_class_type_with_owner(self.table, &c),
            );
            let Ok(found) = self.field_for_use(&ct, name, expr.span, false) else {
                return Type::Error;
            };
            if let Some((field, ty)) = found {
                if !field.is_static() && !self.has_enclosing_instance(cls_sym) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::ACCESS,
                        expr.span,
                        format!(
                            "non-static variable {name} cannot be referenced from a static context"
                        ),
                    ));
                }
                let is_static = field.is_static();
                if field.deprecated && !self.in_deprecated_decl {
                    self.emit_lint_warning(
                        "deprecation",
                        expr.span,
                        format!(
                            "{} in {} has been deprecated",
                            field.name,
                            field.owner.replace(['/', '$'], ".")
                        ),
                    );
                }
                let owner = self.symbolic_owner(field.owner, cls_sym, || field.is_protected());
                if let Some(cv) = field.const_value {
                    self.sema.set_const(expr.id, cv);
                }
                self.sema.set_field_resolution(
                    expr.id,
                    field.owner,
                    Resolution::Field {
                        owner,
                        name: field.name,
                        is_static,
                        ty: ty.clone(),
                        descriptor: Symbol::intern(&field.ty.descriptor()),
                        decl_span: field.span,
                    },
                );
                return ty;
            }
            cur = self.table.get_class_sym(cls_sym);
        }

        // 3. Static imports (single & on-demand) for static fields (with accessibility + ambiguity check)
        if let Some(scope) = self.table.import_scopes.get(&self.file_id) {
            if let Some(pairs) = scope.single_statics.get(name) {
                let mut matched: Vec<(crate::sema::env::FieldSymbol, Type)> = Vec::new();
                for (owner, mem) in pairs {
                    if let Some((field, ty)) = self.table.lookup_field_accessible_ex(
                        &ClassType::simple(owner.as_str()),
                        mem,
                        &self.current_class,
                        false,
                    ) && field.is_static()
                        && !matched
                            .iter()
                            .any(|(f, _)| f.owner == field.owner && f.name == field.name)
                    {
                        matched.push((field, ty));
                    }
                }
                if let (Some((f0, _)), Some((f1, _))) = (matched.first(), matched.get(1)) {
                    let o0 = f0.owner.replace(['/', '$'], ".");
                    let o1 = f1.owner.replace(['/', '$'], ".");
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::UNRESOLVED,
                            expr.span,
                            format!("reference to {name} is ambiguous"),
                        )
                        .with_detail(format!(
                            "both variable {} in {o0} and variable {} in {o1} match",
                            f0.name, f1.name,
                        ))
                        .with_help(format!(
                            "qualify the reference explicitly, e.g., `{o0}.{}`",
                            f0.name
                        )),
                    );
                    return Type::Error;
                }
                if let Some((field, ty)) = matched.into_iter().next() {
                    if let Some(cv) = field.const_value {
                        self.sema.set_const(expr.id, cv);
                    }
                    self.sema.set_resolution(
                        expr.id,
                        Resolution::Field {
                            owner: field.owner,
                            name: field.name,
                            is_static: true,
                            ty: ty.clone(),
                            descriptor: Symbol::intern(&field.ty.descriptor()),
                            decl_span: field.span,
                        },
                    );
                    return ty;
                }
            }
            let mut matched_od: Vec<(crate::sema::env::FieldSymbol, Type)> = Vec::new();
            for owner in &scope.static_on_demand {
                if let Some((field, ty)) = self.table.lookup_field_accessible_ex(
                    &ClassType::simple(owner.as_str()),
                    name,
                    &self.current_class,
                    false,
                ) && field.is_static()
                    && !matched_od
                        .iter()
                        .any(|(f, _)| f.owner == field.owner && f.name == field.name)
                {
                    matched_od.push((field, ty));
                }
            }
            if let (Some((f0, _)), Some((f1, _))) = (matched_od.first(), matched_od.get(1)) {
                let o0 = f0.owner.replace(['/', '$'], ".");
                let o1 = f1.owner.replace(['/', '$'], ".");
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        expr.span,
                        format!("reference to {name} is ambiguous"),
                    )
                    .with_detail(format!(
                        "both variable {} in {o0} and variable {} in {o1} match",
                        f0.name, f1.name,
                    ))
                    .with_help(format!(
                        "qualify the reference explicitly, e.g., `{o0}.{}`",
                        f0.name
                    )),
                );
                return Type::Error;
            }
            if let Some((field, ty)) = matched_od.into_iter().next() {
                if let Some(cv) = field.const_value {
                    self.sema.set_const(expr.id, cv);
                }
                self.sema.set_resolution(
                    expr.id,
                    Resolution::Field {
                        owner: field.owner,
                        name: field.name,
                        is_static: true,
                        ty: ty.clone(),
                        descriptor: Symbol::intern(&field.ty.descriptor()),
                        decl_span: field.span,
                    },
                );
                return ty;
            }
        }

        // 4. Local type or class/interface name (for static field/method access like `Factory.INSTANCE`, `System.out`, `List.of(...)`)
        if let Some(local_internal) = self.lookup_local_type(name) {
            let sym = Symbol::intern(local_internal);
            self.sema.set_resolution(expr.id, Resolution::Type(sym));
            return Type::class_sym(sym);
        }
        match crate::sema::enter::resolve_simple_type_name_checked(
            name,
            &self.current_class,
            self.file_id,
            self.table,
        ) {
            crate::sema::enter::TypeNameResolution::Found(internal) => {
                let sym = Symbol::intern(&internal);
                self.sema.set_resolution(expr.id, Resolution::Type(sym));
                return Type::class_sym(sym);
            }
            crate::sema::enter::TypeNameResolution::Ambiguous(a, b) => {
                let a_dot = a.replace(['/', '$'], ".");
                let b_dot = b.replace(['/', '$'], ".");
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        expr.span,
                        format!("reference to {name} is ambiguous"),
                    )
                    .with_detail(format!("both class {a_dot} and class {b_dot} match"))
                    .with_help(format!(
                        "add an explicit import (e.g., `import {a_dot};`) or qualify the type name"
                    )),
                );
                return Type::Error;
            }
            crate::sema::enter::TypeNameResolution::NotFound => {}
        }

        // 5. Package prefix (e.g. `java` in `java.lang.System.out`) — ONLY permitted as qualifier of `.`!
        if allow_package && self.is_package_prefix(name) {
            self.sema
                .set_resolution(expr.id, Resolution::Package(Symbol::intern(name)));
            return Type::Error;
        }

        if self.is_poisoned_import(name) || self.class_has_error_supertype(&self.current_class) {
            return Type::Error;
        }

        if self.suppress_suggestions > 0 {
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::UNRESOLVED_VARIABLE,
                expr.span,
                "cannot find symbol",
            ));
            return Type::Error;
        }

        let (help, suggs) = self.suggest_unresolved_ident_infos(name, expr.span);
        let mut diag = Diagnostic::error(
            DiagnosticCode::UNRESOLVED_VARIABLE,
            expr.span,
            "cannot find symbol",
        )
        .with_detail_info(crate::diagnostic::DiagnosticDetail::UnresolvedVariable {
            name: name.to_string(),
            expected_type: expected
                .filter(|t| !t.contains_error() && **t != Type::Void)
                .map(ToString::to_string),
            owner: None,
        })
        .with_detail(format!("symbol:   variable {name}"))
        .with_help(help);
        for s in suggs {
            diag = diag.with_suggestion(s);
        }
        self.diagnostics.push(diag);
        Type::Error
    }

    fn is_package_prefix(&self, prefix: &str) -> bool {
        self.table.package_prefix_exists(prefix)
    }

    fn report_inaccessible_field(
        &mut self,
        field: &crate::sema::env::FieldSymbol,
        name: &str,
        span: Span,
    ) {
        let owner_disp = field.owner.replace(['/', '$'], ".");
        let (msg, help) = if (field.access_flags & 0x0002) != 0 {
            (
                format!("{name} has private access in {owner_disp}"),
                format!(
                    "widen `{name}`'s visibility in `{owner_disp}` or expose a getter/setter method"
                ),
            )
        } else if (field.access_flags & 0x0004) != 0 {
            (
                format!("{name} has protected access in {owner_disp}"),
                format!(
                    "make `{name}` `public` in `{owner_disp}`, or access it from a subclass or the same package"
                ),
            )
        } else {
            (
                format!(
                    "{name} is not public in {owner_disp}; cannot be accessed from outside package"
                ),
                format!(
                    "declare `{name}` as `public` in `{owner_disp}` to access it from another package"
                ),
            )
        };
        let mut diag = Diagnostic::error(DiagnosticCode::ACCESS, span, msg).with_help(help);
        if !field.span.file.is_synthetic() {
            diag = diag.with_label(Label::secondary(
                field.span,
                format!("`{name}` declared here"),
            ));
        }
        self.diagnostics.push(diag);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles package/nested-type continuations, array length, accessibility, and constant folding"
    )]
    fn check_field_access(
        &mut self,
        expr: &Expr,
        receiver: ExprId,
        name: &str,
        name_span: Span,
        allow_package: bool,
    ) -> Type {
        let recv_ty = self.check_expr_inner(receiver, None, true);
        if name == "<error>" {
            return Type::Error;
        }
        let recv_pkg_or_type = match self.sema.get_resolution(receiver) {
            Some(Resolution::Package(pkg)) => Some((true, *pkg)),
            Some(Resolution::Type(owner)) => Some((false, *owner)),
            _ => None,
        };

        // Package prefix continuation (`java.util` -> `java/util` or `java.lang.System` -> `Type`)
        if let Some((true, pkg)) = recv_pkg_or_type {
            let combined = format!("{pkg}/{name}");
            if self
                .table
                .visible_type(self.file_id, &combined, &self.current_class)
            {
                let sym = Symbol::intern(&combined);
                self.sema.set_resolution(expr.id, Resolution::Type(sym));
                return Type::class_sym(sym);
            }
            if allow_package && self.is_package_prefix(&combined) {
                self.sema
                    .set_resolution(expr.id, Resolution::Package(Symbol::intern(&combined)));
                return Type::Error;
            }
            if allow_package {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        expr.span,
                        format!("package {} does not exist", combined.replace('/', ".")),
                    )
                    .with_help(
                        "check the package/class spelling and verify the dependency is on `--class-path`",
                    ),
                );
            } else {
                self.diagnostics.push(
                    Diagnostic::error(DiagnosticCode::UNRESOLVED, name_span, "cannot find symbol")
                        .with_detail(format!("symbol:   class {name}"))
                        .with_detail(format!("location: package {}", pkg.replace('/', ".")))
                        .with_help(
                            "check the class name spelling or verify the dependency is on `--class-path`",
                        ),
                );
            }
            return Type::Error;
        }

        // Nested class access (`Outer.Inner`) or static field access (`System.out`)
        if let Some((false, owner)) = recv_pkg_or_type {
            let owner_ct = ClassType::simple_sym(owner);
            let Ok(found) = self.field_for_use(&owner_ct, name, name_span, false) else {
                return Type::Error;
            };
            if let Some((field, ty)) = found {
                if !field.is_static() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            name_span,
                            format!(
                                "non-static variable {name} cannot be referenced from a static context"
                            ),
                        )
                        .with_help(format!(
                            "declare `{name}` as `static`, or access it on an instance of `{}`",
                            owner.replace(['/', '$'], ".")
                        )),
                    );
                }
                if field.deprecated && !self.in_deprecated_decl {
                    self.emit_lint_warning(
                        "deprecation",
                        name_span,
                        format!(
                            "{} in {} has been deprecated",
                            field.name,
                            field.owner.replace(['/', '$'], ".")
                        ),
                    );
                }
                let owner = self
                    .symbolic_owner(field.owner, owner_ct.internal_name, || field.is_protected());
                if field.is_static()
                    && let Some(cv) = field.const_value
                {
                    self.sema.set_const(expr.id, cv);
                }
                self.sema.set_field_resolution(
                    expr.id,
                    field.owner,
                    Resolution::Field {
                        owner,
                        name: field.name,
                        is_static: true,
                        ty: ty.clone(),
                        descriptor: Symbol::intern(&field.ty.descriptor()),
                        decl_span: field.span,
                    },
                );
                return ty;
            }
            if let Some(nested) = find_nested_type_in_hierarchy(self.table, owner.as_str(), name)
                && self
                    .table
                    .visible_type(self.file_id, &nested, &self.current_class)
            {
                let sym = Symbol::intern(&nested);
                self.sema.set_resolution(expr.id, Resolution::Type(sym));
                return Type::class_sym(sym);
            }
            if let Some((inaccessible, _)) = self.table.lookup_field(&owner_ct, name) {
                self.report_inaccessible_field(&inaccessible, name, name_span);
                return Type::Error;
            }
            let (help, sugg) = self.suggest_unresolved_field_info(&owner_ct, name, name_span, true);
            let mut diag =
                Diagnostic::error(DiagnosticCode::UNRESOLVED, name_span, "cannot find symbol")
                    .with_detail(format!("symbol:   variable {name}"))
                    .with_detail(format!("location: class {}", owner.replace('/', ".")))
                    .with_help(help);
            if let Some(s) = sugg {
                diag = diag.with_suggestion(s);
            }
            self.diagnostics.push(diag);
            return Type::Error;
        }

        if recv_ty.is_error() {
            return Type::Error;
        }

        // Array `.length`
        if matches!(recv_ty, Type::Array(_)) && name == "length" {
            self.sema.set_resolution(expr.id, Resolution::ArrayLength);
            return Type::Primitive(PrimitiveKind::Int);
        }

        let is_super_recv = matches!(self.arena.expr(receiver).kind, ExprKind::Super(_));
        // An anonymous diamond carries its inferred supertype for generic
        // lookup, but a field declared by the anonymous class hides inherited fields.
        let owners = if let Type::Intersection(parts) = &recv_ty
            && let Some(Type::Class(anon)) = parts.last()
            && self
                .table
                .get_source_class_sym(anon.internal_name)
                .is_some_and(|c| {
                    c.simple_name.is_empty() && c.find_field(Symbol::intern(name)).is_some()
                }) {
            vec![anon.clone()]
        } else {
            type_to_class_types_in_table(self.table, &recv_ty)
        };
        let mut selected: Option<(&ClassType, crate::sema::FieldSymbol, Type)> = None;
        for ct in &owners {
            let Ok(found) = self.field_for_use(ct, name, name_span, is_super_recv) else {
                return Type::Error;
            };
            if let Some((field, ty)) = found {
                if selected
                    .as_ref()
                    .is_some_and(|(_, prev, _)| prev.owner != field.owner)
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        name_span,
                        format!("reference to {name} is ambiguous"),
                    ));
                    return Type::Error;
                }
                if selected.is_none() {
                    selected = Some((ct, field, ty));
                }
            }
        }
        if let Some((ct, field, ty)) = selected {
            let is_static = field.is_static();
            if field.deprecated && !self.in_deprecated_decl {
                self.emit_lint_warning(
                    "deprecation",
                    name_span,
                    format!(
                        "{} in {} has been deprecated",
                        field.name,
                        field.owner.replace(['/', '$'], ".")
                    ),
                );
            }
            if is_static && !is_super_recv {
                self.emit_lint_warning(
                    "static",
                    name_span,
                    format!(
                        "static variable {name} should be qualified by type name, {}",
                        field.owner.replace(['/', '$'], ".")
                    ),
                );
            }
            // JLS §15.29: expression-qualified field accesses (`expr.CONST`) are NOT compile-time
            // constant expressions; receiver evaluation and (for instance fields) null checks must
            // be preserved during code generation.
            self.sema.set_field_resolution(
                expr.id,
                field.owner,
                Resolution::Field {
                    owner: self
                        .symbolic_owner(field.owner, ct.internal_name, || field.is_protected()),
                    name: field.name,
                    is_static,
                    ty: ty.clone(),
                    descriptor: Symbol::intern(&field.ty.descriptor()),
                    decl_span: field.span,
                },
            );
            return ty;
        }
        for ct in &owners {
            if let Some((inaccessible, _)) = self.table.lookup_field(ct, name) {
                self.report_inaccessible_field(&inaccessible, name, name_span);
                return Type::Error;
            }
        }

        let (help, sugg) = if matches!(recv_ty, Type::Array(_)) {
            if suggest_similar_name(name, ["length"]).is_some() {
                (
                    "did you mean `length`?".to_string(),
                    Some(Suggestion::new(
                        name_span,
                        "length",
                        "rename to `length`",
                        Applicability::MaybeIncorrect,
                    )),
                )
            } else {
                ("arrays only expose the `.length` field".to_string(), None)
            }
        } else if let Some(ct) = type_to_class_type_in_table(self.table, &recv_ty) {
            self.suggest_unresolved_field_info(&ct, name, name_span, false)
        } else {
            (
                format!("type `{recv_ty}` has no field named `{name}`"),
                None,
            )
        };
        let mut diag = Diagnostic::error(
            DiagnosticCode::UNRESOLVED_VARIABLE,
            name_span,
            "cannot find symbol",
        )
        .with_detail_info(crate::diagnostic::DiagnosticDetail::UnresolvedVariable {
            name: name.to_string(),
            expected_type: None,
            owner: Some(recv_ty.to_string()),
        })
        .with_detail(format!("symbol:   variable {name}"))
        .with_detail(format!("location: type {recv_ty}"))
        .with_help(help);
        if let Some(s) = sugg {
            diag = diag.with_suggestion(s);
        }
        self.diagnostics.push(diag);
        Type::Error
    }

    fn resolve_invocation_type_args(&mut self, explicit_type_args: &[TypeRef]) -> Vec<Type> {
        explicit_type_args
            .iter()
            .map(|t| {
                let r = self.resolve_local_or_type_ref(t);
                if matches!(r, Type::Primitive(_) | Type::Void) {
                    let r_str = r.to_string();
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::PRIMITIVE_TYPE_ARG,
                        t.span(),
                        "unexpected type",
                    )
                    .with_ide_message(format!(
                        "primitive type `{r_str}` cannot be used as a generic type argument"
                    ))
                    .with_detail("required: reference")
                    .with_detail(format!("found:    {r_str}"))
                    .with_help(primitive_arg_help(&r));
                    if let Some(wrapper) = boxed_wrapper_suggestion(&r_str) {
                        diag = diag.with_suggestion(Suggestion::new(
                            t.span(),
                            wrapper,
                            format!("use `{wrapper}` instead of `{r_str}`"),
                            Applicability::MachineApplicable,
                        ));
                    }
                    self.diagnostics.push(diag);
                    Type::Error
                } else {
                    r
                }
            })
            .collect()
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "Resolves method call across static/instance receivers, enclosing scopes, and static imports per JLS §15.12"
    )]
    fn check_method_call(
        &mut self,
        expr: &Expr,
        receiver: Option<ExprId>,
        explicit_type_args: &[TypeRef],
        name: &str,
        name_span: Span,
        args: &[ExprId],
        expected: Option<&Type>,
    ) -> Type {
        if name == "<error>" {
            if let Some(recv) = receiver {
                let _ = self.check_expr_inner(recv, None, true);
            }
            for &a in args {
                let _ = self.check_expr(a, Some(&Type::Error));
            }
            return Type::Error;
        }
        let resolved_targs = self.resolve_invocation_type_args(explicit_type_args);

        if let Some(recv) = receiver {
            let recv_ty = self.check_expr_inner(recv, None, true);
            if let Some(&Resolution::Package(pkg)) = self.sema.get_resolution(recv) {
                let arg_tys: Vec<Type> = args
                    .iter()
                    .map(|&a| self.check_expr(a, Some(&Type::Error)))
                    .collect();
                let arg_str = format_type_list(&arg_tys);
                self.diagnostics.push(
                    Diagnostic::error(DiagnosticCode::UNRESOLVED, name_span, "cannot find symbol")
                        .with_detail(format!("symbol:   method {name}({arg_str})"))
                        .with_detail(format!("location: package {}", pkg.replace('/', ".")))
                        .with_help("methods must be called on a class or instance, not a package"),
                );
                return Type::Error;
            }
            if recv_ty.contains_error() {
                for &a in args {
                    let _ = self.check_expr(a, Some(&Type::Error));
                }
                return Type::Error;
            }
            if matches!(recv_ty, Type::Primitive(_) | Type::Void | Type::Null) {
                for &a in args {
                    let _ = self.check_expr(a, Some(&Type::Error));
                }
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        self.arena.expr_span(recv),
                        format!("{recv_ty} cannot be dereferenced"),
                    )
                    .with_help(if matches!(recv_ty, Type::Primitive(_)) {
                        format!(
                            "primitive type `{recv_ty}` has no methods; use a static helper (e.g., `String.valueOf(...)`) or its wrapper class"
                        )
                    } else {
                        "cannot invoke a method on `null` or `void`".to_string()
                    }),
                );
                return Type::Error;
            }
            // JLS §10.7: Every array type `T[]` has a `public` method `clone()` returning `T[]`.
            if matches!(recv_ty, Type::Array(_)) && name == "clone" && args.is_empty() {
                self.sema.set_resolution(
                    expr.id,
                    Resolution::Method(Arc::new(MethodResolution {
                        owner: recv_ty.internal_symbol(),
                        name: Symbol::intern("clone"),
                        descriptor: Symbol::intern("()Ljava/lang/Object;"),
                        owner_is_interface: false,
                        is_static: false,
                        is_private: false,
                        varargs_elem_type: None,
                        param_types: Vec::new(),
                        return_type: recv_ty.clone(),
                        erased_return_type: Type::object(),
                        decl_span: Span::SYNTHETIC,
                    })),
                );
                return recv_ty;
            }
            let owner_cts = type_to_class_types_in_table(self.table, &recv_ty);
            let is_static_recv =
                matches!(self.sema.get_resolution(recv), Some(Resolution::Type(_)));
            let is_super_recv = matches!(self.arena.expr(recv).kind, ExprKind::Super(_));
            let resolved = if owner_cts.len() <= 1 {
                let owner_ct = owner_cts
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| ClassType::simple("java/lang/Object"));
                let prev_static = self.static_call_recv;
                self.static_call_recv = is_static_recv;
                let res = self.resolve_call_ext(
                    &owner_ct,
                    name,
                    &resolved_targs,
                    args,
                    expected,
                    name_span,
                    false,
                    is_super_recv,
                );
                self.static_call_recv = prev_static;
                res
            } else {
                // Intersection type / multi-bound TypeVar: filter accessibility per bound BEFORE
                // merging abstract methods across bounds so inaccessible methods never shadow or
                // corrupt accessible ones (JLS §6.6 + JPMS).
                let combined = methods_across_bounds_filtered(
                    self.table,
                    &owner_cts,
                    name,
                    |bound_owner, cand| {
                        self.is_member_accessible_for_owner(
                            &cand.symbol.owner,
                            cand.symbol.access_flags,
                            is_super_recv,
                            cand.symbol.is_static(),
                            bound_owner.internal_name,
                        ) && (self
                            .table
                            .module_accessible(self.file_id, &bound_owner.internal_name)
                            || self
                                .table
                                .module_accessible(self.file_id, &cand.symbol.owner))
                    },
                );
                if combined.is_empty() {
                    let arg_tys: Vec<Type> = args
                        .iter()
                        .map(|&a| self.check_expr(a, Some(&Type::Error)))
                        .collect();
                    let arg_str = format_type_list(&arg_tys);
                    let (help, sugg) = self.suggest_unresolved_method_info_for_owners(
                        &owner_cts,
                        name,
                        name_span,
                        is_static_recv,
                    );
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::UNRESOLVED,
                        name_span,
                        "cannot find symbol",
                    )
                    .with_detail(format!("symbol:   method {name}({arg_str})"))
                    .with_detail(format!("location: type {recv_ty}"))
                    .with_help(help);
                    if let Some(s) = sugg {
                        diag = diag.with_suggestion(s);
                    }
                    self.diagnostics.push(diag);
                    None
                } else {
                    self.resolve_call_from_candidates(
                        &combined,
                        &resolved_targs,
                        args,
                        expected,
                        name_span,
                    )
                }
            };
            if let Some((mut res, mut ret_ty)) = resolved {
                let declaring_owner = match &res {
                    Resolution::Method(m) => Some(m.owner),
                    _ => None,
                };
                if is_super_recv
                    && let Resolution::Method(method) = &res
                    && self.table.get_class_sym(method.owner).is_some_and(|owner| {
                        owner.methods.iter().any(|m| {
                            m.name == method.name
                                && m.descriptor == method.descriptor
                                && m.is_abstract()
                        })
                    })
                {
                    self.reject_abstract_super(name_span, method.name);
                }
                self.qualify_method(&mut res, recv_ty.erasure().internal_symbol());
                if matches!(self.arena.expr(recv).kind, ExprKind::Super(_))
                    && let Resolution::Method(m) = &mut res
                    && m.owner_is_interface
                {
                    // Both super and Outer.super can inherit an interface default.
                    // The constant-pool reference kind must follow the new owner.
                    let m = Arc::make_mut(m);
                    m.owner = recv_ty.erasure().internal_symbol();
                    m.owner_is_interface = self
                        .table
                        .get_class_sym(m.owner)
                        .is_some_and(|c| c.is_interface());
                }
                if is_static_recv
                    && let Resolution::Method(m) = &res
                    && !m.is_static
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            name_span,
                            format!(
                                "non-static method {name} cannot be referenced from a static context"
                            ),
                        )
                        .with_help(format!(
                            "declare `{name}` as `static`, or call it on an instance of `{recv_ty}`"
                        )),
                    );
                }
                if !is_static_recv
                    && let Resolution::Method(m) = &res
                    && m.is_static
                {
                    let owner = m.owner;
                    if self
                        .table
                        .get_class_sym(owner)
                        .is_some_and(|cls| cls.is_interface())
                    {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            name_span,
                            "illegal static interface method call",
                        ));
                    } else {
                        self.emit_lint_warning(
                            "static",
                            name_span,
                            format!(
                                "static method {name} should be qualified by type name, {}",
                                owner.replace(['/', '$'], ".")
                            ),
                        );
                    }
                }
                if !is_static_recv
                    && self.is_lint_active("unchecked")
                    && let Type::Class(recv_ct) = &recv_ty
                    && recv_ct.is_raw
                    && let Resolution::Method(m) = &res
                    && !m.is_static
                    && let Some(owner_cls) =
                        self.table.get_class_sym(declaring_owner.unwrap_or(m.owner))
                    && let Some(msym) = owner_cls
                        .methods
                        .iter()
                        .find(|ms| ms.name == m.name && ms.descriptor == m.descriptor)
                    && msym.params.iter().any(type_uses_generics)
                {
                    let mname = m.name;
                    let params_str = msym
                        .params
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",");
                    self.emit_lint_warning(
                        "unchecked",
                        name_span,
                        format!(
                            "unchecked call to {mname}({params_str}) as a member of the raw type {}",
                            recv_ct.internal_name.replace(['/', '$'], ".")
                        ),
                    );
                }
                // JLS §4.3.2: `expr.getClass()` has static type `Class<? extends |T|>` where `T` is the receiver type.
                if name == "getClass" && args.is_empty() && !is_static_recv && !recv_ty.is_error() {
                    ret_ty = Type::Class(ClassType::parameterized(
                        Symbol::CLASS,
                        vec![TypeArg::Wildcard {
                            upper: Some(Arc::new(recv_ty.erasure())),
                            lower: None,
                        }],
                    ));
                }
                // Qualified `Outer.super.m(...)` from inside an inner/anonymous class requires a synthetic
                // static accessor on `Outer` because JVMS §4.9.2 forbids `invokespecial` on an enclosing
                // class's superclass directly from an inner class.
                if let ExprKind::Super(Some(qn)) = &self.arena.expr(recv).kind
                    && let Resolution::Method(m) = &res
                    && !m.is_static
                {
                    self.register_super_accessor(
                        expr.id,
                        qn,
                        &m.owner,
                        &m.name,
                        &m.descriptor,
                        m.owner_is_interface,
                    );
                }
                let throws = std::mem::take(&mut self.last_call_throws);
                if !throws.is_empty() {
                    self.sema.call_throws.insert(expr.id, throws);
                }
                self.sema.set_resolution(expr.id, res);
                return ret_ty;
            }
            return Type::Error;
        }

        // Unqualified method call: search current class -> enclosing classes -> static imports.
        // For anonymous diamond classes, merge the anonymous class's own methods with its
        // inferred parameterized supertype's methods in one candidate pool so own overloads
        // are not hidden by `inferred_super` and inherited methods retain parameterized types.
        let mut search_owners: Vec<(ClassType, Option<ClassType>)> = Vec::new();
        let mut cur = Some(Symbol::intern(&self.current_class));
        while let Some(cls_sym) = cur {
            let inferred_super =
                self.anon_diamond_supers
                    .get(cls_sym.as_str())
                    .and_then(|t| match t {
                        Type::Class(c) => Some(c.clone()),
                        _ => None,
                    });
            let ct = self.table.get_class_sym(cls_sym).map_or_else(
                || ClassType::simple_sym(cls_sym),
                |c| default_class_type_with_owner(self.table, &c),
            );
            search_owners.push((ct, inferred_super));
            cur = self
                .table
                .get_class_sym(cls_sym)
                .and_then(|c| c.enclosing_class);
        }
        for (owner_ct, inferred_super) in &search_owners {
            let candidates = if let Some(sup_ct) = inferred_super {
                let mut own: Vec<CandidateMethod> = self
                    .table
                    .collect_methods(owner_ct, name)
                    .into_iter()
                    .filter(|c| {
                        self.is_member_accessible(&c.symbol.owner, c.symbol.access_flags, false)
                    })
                    .collect();
                let sup: Vec<CandidateMethod> = self
                    .table
                    .collect_methods(sup_ct, name)
                    .into_iter()
                    .filter(|c| {
                        self.is_member_accessible(&c.symbol.owner, c.symbol.access_flags, false)
                    })
                    .collect();
                let mut merged: Vec<CandidateMethod> = Vec::with_capacity(own.len() + sup.len());
                // Prefer directly declared anonymous-class methods first (they override super).
                let own_declared: Vec<CandidateMethod> = own
                    .iter()
                    .filter(|c| c.symbol.owner == owner_ct.internal_name)
                    .cloned()
                    .collect();
                merged.extend(own_declared.iter().cloned());
                // Add parameterized supertype methods not overridden by the anonymous class.
                for sc in sup {
                    let overridden =
                        own_declared.iter().any(|oc| {
                            oc.subst_params.len() == sc.subst_params.len()
                                && oc.subst_params.iter().zip(sc.subst_params.iter()).all(
                                    |(a, b)| a.erasure().descriptor() == b.erasure().descriptor(),
                                )
                        });
                    if !overridden {
                        merged.push(sc);
                    }
                }
                // Keep any other inherited methods from `owner_ct` (e.g. `Object`) not yet present.
                own.retain(|oc| {
                    oc.symbol.owner != owner_ct.internal_name
                        && !merged.iter().any(|mc| {
                            mc.symbol.owner == oc.symbol.owner
                                && mc.symbol.name == oc.symbol.name
                                && mc.symbol.descriptor == oc.symbol.descriptor
                        })
                });
                merged.extend(own);
                merged
            } else {
                let mut cands = self.table.collect_methods(owner_ct, name);
                cands.retain(|c| {
                    self.is_member_accessible(&c.symbol.owner, c.symbol.access_flags, false)
                });
                cands
            };
            if candidates.is_empty() {
                continue;
            }
            if let Some((mut res, mut ret_ty)) = self.resolve_call_from_candidates(
                &candidates,
                &resolved_targs,
                args,
                expected,
                name_span,
            ) {
                self.qualify_method(&mut res, owner_ct.internal_name);
                let unavailable = if owner_ct.internal_name == self.current_class {
                    self.in_static_context || self.early
                } else {
                    !self.has_enclosing_instance(owner_ct.internal_name)
                };
                if unavailable
                    && let Resolution::Method(m) = &res
                    && !m.is_static
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            name_span,
                            format!(
                                "non-static method {name} cannot be referenced from a static context"
                            ),
                        )
                        .with_help(format!(
                            "declare `{name}` as `static`, or invoke it on an instance"
                        )),
                    );
                }
                // JLS §4.3.2: unqualified `getClass()` has static type `Class<? extends EnclosingClass>`.
                if name == "getClass" && args.is_empty() {
                    ret_ty = Type::Class(ClassType::parameterized(
                        Symbol::CLASS,
                        vec![TypeArg::Wildcard {
                            upper: Some(Arc::new(Type::class_sym(owner_ct.internal_name))),
                            lower: None,
                        }],
                    ));
                }
                let throws = std::mem::take(&mut self.last_call_throws);
                if !throws.is_empty() {
                    self.sema.call_throws.insert(expr.id, throws);
                }
                self.sema.set_resolution(expr.id, res);
                return ret_ty;
            }
            // Candidates existed in this owner but none matched argument types — error already reported.
            return Type::Error;
        }

        // Static-imported methods: pool single-static-import candidates first, then static-on-demand
        // candidates (JLS §15.12.1 / §7.5.3-4), so overloads and ambiguities across imported types
        // are resolved together.
        if let Some(scope) = self.table.import_scopes.get(&self.file_id) {
            let mut single_owners: Vec<ClassType> = Vec::new();
            if let Some(pairs) = scope.single_statics.get(name) {
                for (owner, _) in pairs {
                    single_owners.push(ClassType::simple(owner.clone()));
                }
            }
            let on_demand_owners: Vec<ClassType> = scope
                .static_on_demand
                .iter()
                .map(|o| ClassType::simple(o.clone()))
                .collect();
            for tier in [&single_owners, &on_demand_owners] {
                if tier.is_empty() {
                    continue;
                }
                let mut pooled: Vec<CandidateMethod> = Vec::new();
                let mut import_owners: Vec<Symbol> = Vec::new();
                for owner_ct in tier {
                    let owner_mod_ok = self
                        .table
                        .module_accessible(self.file_id, &owner_ct.internal_name);
                    for c in self.table.collect_methods(owner_ct, name) {
                        if c.symbol.is_static()
                            && self.is_member_accessible_for_owner(
                                &c.symbol.owner,
                                c.symbol.access_flags,
                                false,
                                true,
                                owner_ct.internal_name,
                            )
                            && (owner_mod_ok
                                || self.table.module_accessible(self.file_id, &c.symbol.owner))
                        {
                            import_owners.push(owner_ct.internal_name);
                            pooled.push(c);
                        }
                    }
                }
                if pooled.is_empty() {
                    continue;
                }
                if let Some((mut res, ret_ty)) = self.resolve_call_from_candidates(
                    &pooled,
                    &resolved_targs,
                    args,
                    expected,
                    name_span,
                ) {
                    if let Resolution::Method(m) = &res
                        && let Some(qual_owner) = pooled
                            .iter()
                            .zip(import_owners.iter())
                            .find(|(c, _)| {
                                c.symbol.owner == m.owner
                                    && c.symbol.name == m.name
                                    && c.symbol.descriptor == m.descriptor
                            })
                            .map(|(_, &o)| o)
                    {
                        self.qualify_method(&mut res, qual_owner);
                    }
                    let throws = std::mem::take(&mut self.last_call_throws);
                    if !throws.is_empty() {
                        self.sema.call_throws.insert(expr.id, throws);
                    }
                    self.sema.set_resolution(expr.id, res);
                    return ret_ty;
                }
                return Type::Error;
            }
        }

        let arg_tys: Vec<Type> = args
            .iter()
            .map(|&a| self.check_expr(a, Some(&Type::Error)))
            .collect();
        if self.class_has_error_supertype(&self.current_class) {
            return Type::Error;
        }
        let arg_display: Vec<String> = args
            .iter()
            .zip(arg_tys.iter())
            .map(|(&a, t)| {
                if t.contains_error() {
                    match self.arena.expr(a).kind {
                        ExprKind::Lambda(_) => "<lambda>".to_string(),
                        ExprKind::MethodRef(_) => "<method reference>".to_string(),
                        _ => "Object".to_string(),
                    }
                } else {
                    t.to_string()
                }
            })
            .collect();
        let arg_str = arg_display.join(", ");
        let (help, sugg) = self.suggest_unresolved_unqualified_method_info(
            name,
            name_span,
            expr.span,
            args.is_empty(),
            self.stmt_expr_id == Some(expr.id),
        );
        let mut diag = Diagnostic::error(
            DiagnosticCode::UNRESOLVED_METHOD,
            name_span,
            "cannot find symbol",
        )
        .with_detail_info(crate::diagnostic::DiagnosticDetail::UnresolvedMethod {
            name: name.to_string(),
            arg_types: arg_display,
            receiver_type: None,
            expected_return: expected
                .filter(|t| !t.contains_error())
                .map(ToString::to_string),
        })
        .with_detail(format!("symbol:   method {name}({arg_str})"))
        .with_help(help);
        if let Some(s) = sugg {
            diag = diag.with_suggestion(s);
        }
        self.diagnostics.push(diag);
        Type::Error
    }

    #[expect(clippy::too_many_arguments, reason = "overload resolution context")]
    fn resolve_call(
        &mut self,
        owner: &ClassType,
        name: &str,
        explicit_targs: &[Type],
        args: &[ExprId],
        expected: Option<&Type>,
        span: Span,
        is_ctor: bool,
    ) -> Option<(Resolution, Type)> {
        self.resolve_call_ext(
            owner,
            name,
            explicit_targs,
            args,
            expected,
            span,
            is_ctor,
            false,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "overload resolution context")]
    fn resolve_call_ext(
        &mut self,
        owner: &ClassType,
        name: &str,
        explicit_targs: &[Type],
        args: &[ExprId],
        expected: Option<&Type>,
        span: Span,
        is_ctor: bool,
        allow_protected_ctor: bool,
    ) -> Option<(Resolution, Type)> {
        if name == "<error>" {
            for &a in args {
                let _ = self.check_expr(a, Some(&Type::Error));
            }
            return None;
        }
        let mut candidates = self.table.collect_methods(owner, name);
        let owner_module_ok = self
            .table
            .module_accessible(self.file_id, &owner.internal_name);
        let mut inaccessible = Vec::new();
        let all_ok = candidates.iter().all(|c| {
            self.is_member_accessible_for_owner(
                &c.symbol.owner,
                c.symbol.access_flags,
                allow_protected_ctor,
                c.symbol.is_static(),
                owner.internal_name,
            ) && (owner_module_ok || self.table.module_accessible(self.file_id, &c.symbol.owner))
        });
        if !all_ok {
            let mut accessible = Vec::with_capacity(candidates.len());
            for c in candidates {
                let ok = self.is_member_accessible_for_owner(
                    &c.symbol.owner,
                    c.symbol.access_flags,
                    allow_protected_ctor,
                    c.symbol.is_static(),
                    owner.internal_name,
                ) && (owner_module_ok
                    || self.table.module_accessible(self.file_id, &c.symbol.owner));
                if ok {
                    accessible.push(c);
                } else {
                    inaccessible.push(c);
                }
            }
            candidates = accessible;
        }
        if candidates.is_empty() {
            let arg_tys: Vec<Type> = args
                .iter()
                .map(|&a| self.check_expr(a, Some(&Type::Error)))
                .collect();
            let arg_str = format_type_list(&arg_tys);
            if let Some(inacc) = inaccessible
                .iter()
                .find(|c| {
                    c.subst_params.len() == args.len()
                        && c.subst_params
                            .iter()
                            .zip(arg_tys.iter())
                            .all(|(p, a)| self.assignment_conversion(p, a))
                })
                .or_else(|| {
                    inaccessible
                        .iter()
                        .find(|c| c.subst_params.len() == args.len())
                })
                .or_else(|| inaccessible.first())
            {
                self.diagnose_inaccessible_call(inacc, owner, name, span, is_ctor);
            } else if !is_ctor {
                let (help, sugg) = self.suggest_unresolved_method_info_for_owners(
                    std::slice::from_ref(owner),
                    name,
                    span,
                    self.static_call_recv,
                );
                let mut diag =
                    Diagnostic::error(DiagnosticCode::UNRESOLVED, span, "cannot find symbol")
                        .with_detail(format!("symbol:   method {name}({arg_str})"))
                        .with_detail(format!(
                            "location: class {}",
                            owner.internal_name.replace('/', ".")
                        ))
                        .with_help(help);
                if let Some(s) = sugg {
                    diag = diag.with_suggestion(s);
                }
                self.diagnostics.push(diag);
            }
            return None;
        }
        self.resolve_call_from_candidates(&candidates, explicit_targs, args, expected, span)
    }

    fn diagnose_inaccessible_call(
        &mut self,
        inacc: &CandidateMethod,
        owner: &ClassType,
        name: &str,
        span: Span,
        is_ctor: bool,
    ) {
        let owner_disp = inacc.symbol.owner.replace(['/', '$'], ".");
        let display_name = if is_ctor {
            owner
                .internal_name
                .rsplit(['/', '$'])
                .next()
                .unwrap_or(owner.internal_name.as_str())
        } else {
            name
        };
        let param_str = format_type_list(&inacc.subst_params);
        if !self
            .table
            .module_accessible(self.file_id, &inacc.symbol.owner)
            && !self
                .table
                .module_accessible(self.file_id, &owner.internal_name)
        {
            self.diagnostics
                .push(self.table.type_invisibility_diagnostic(
                    self.file_id,
                    &inacc.symbol.owner,
                    &owner_disp,
                    span,
                ));
        } else {
            let (msg, help) = if (inacc.symbol.access_flags & 0x0002) != 0 {
                (
                    format!("{display_name}({param_str}) has private access in {owner_disp}"),
                    if is_ctor {
                        format!(
                            "make a constructor of `{display_name}` accessible (e.g., `public` or `protected`) or use a static factory method"
                        )
                    } else {
                        format!(
                            "widen `{display_name}`'s visibility in `{owner_disp}` or call a public wrapper method"
                        )
                    },
                )
            } else if (inacc.symbol.access_flags & 0x0004) != 0 {
                (
                    format!("{display_name}({param_str}) has protected access in {owner_disp}"),
                    if is_ctor {
                        format!(
                            "subclass `{display_name}` or widen its constructor visibility in `{owner_disp}`"
                        )
                    } else {
                        format!(
                            "access `{display_name}()` through an instance of the current subclass, or widen its visibility in `{owner_disp}`"
                        )
                    },
                )
            } else {
                (
                    format!(
                        "{display_name}({param_str}) is not public in {owner_disp}; cannot be accessed from outside package"
                    ),
                    format!(
                        "declare `{display_name}` as `public` in `{owner_disp}` to call it from another package"
                    ),
                )
            };
            let mut diag = Diagnostic::error(DiagnosticCode::ACCESS, span, msg).with_help(help);
            if !inacc.symbol.span.file.is_synthetic() && inacc.symbol.span != span {
                diag = diag.with_label(Label::secondary(
                    inacc.symbol.span,
                    format!("`{display_name}({param_str})` declared here"),
                ));
            }
            self.diagnostics.push(diag);
        }
    }

    /// JLS §6.6 accessibility check for methods and constructors.
    fn is_member_accessible(
        &self,
        member_owner: &str,
        access_flags: u16,
        allow_protected: bool,
    ) -> bool {
        self.is_member_accessible_for_owner(
            member_owner,
            access_flags,
            allow_protected,
            true,
            Symbol::intern(member_owner),
        )
    }

    /// JLS §6.6 + §6.6.2 accessibility check enforcing receiver-subtype restrictions on cross-package
    /// `protected` instance members.
    fn is_member_accessible_for_owner(
        &self,
        member_owner: &str,
        access_flags: u16,
        allow_protected: bool,
        is_static: bool,
        qualifier_owner: Symbol,
    ) -> bool {
        self.table.is_member_accessible_for_owner(
            &self.current_class,
            member_owner,
            access_flags,
            allow_protected,
            is_static,
            qualifier_owner,
        )
    }

    #[expect(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        reason = "3-phase JLS §15.12 overload resolution with iterative poly-argument generic inference"
    )]
    fn resolve_call_from_candidates(
        &mut self,
        candidates: &[CandidateMethod],
        explicit_targs: &[Type],
        args: &[ExprId],
        expected: Option<&Type>,
        span: Span,
    ) -> Option<(Resolution, Type)> {
        self.last_call_throws.clear();
        for candidate in candidates {
            self.sema.record_overload(candidate, args.len());
        }
        // JLS §15.12.3: `@MethodHandle.PolymorphicSignature` methods (e.g. `MethodHandle.invokeExact`,
        // `VarHandle.get`/`set`/`compareAndSet`) accept arbitrary argument counts/types and adopt the
        // exact call-site polymorphic JVM descriptor!
        if let Some(poly_cand) = candidates
            .iter()
            .find(|c| c.symbol.is_polymorphic_signature)
        {
            let mut poly_params = Vec::with_capacity(args.len());
            for &a in args {
                let t = self.check_expr(a, None);
                let erased = if t == Type::Null {
                    Type::class("java/lang/Void")
                } else if t == Type::Error {
                    Type::object()
                } else {
                    t.erasure()
                };
                poly_params.push(erased);
            }
            let poly_ret = if poly_cand.symbol.return_type == Type::Void {
                Type::Void
            } else if !poly_cand.symbol.return_type.is_object() {
                poly_cand.symbol.return_type.clone()
            } else if let Some((id, ty, used)) = &mut self.cast_target
                && matches!(
                    &self.arena.expr(*id).kind,
                    ExprKind::MethodCall(mc_id) if self.arena.method_call(*mc_id).name.span == span
                )
            {
                *used = true;
                ty.clone()
            } else if expected == Some(&Type::Void) {
                Type::Void
            } else {
                poly_cand.symbol.return_type.clone()
            };
            let poly_desc = Symbol::intern(&method_descriptor(&poly_params, &poly_ret));
            let res = Resolution::Method(Arc::new(MethodResolution {
                owner: poly_cand.symbol.owner,
                name: poly_cand.symbol.name,
                descriptor: poly_desc,
                owner_is_interface: poly_cand.owner_is_interface,
                is_static: poly_cand.symbol.is_static(),
                is_private: poly_cand.symbol.is_private(),
                varargs_elem_type: None,
                param_types: poly_params,
                return_type: poly_ret.clone(),
                erased_return_type: poly_ret.erasure(),
                decl_span: poly_cand.symbol.span,
            }));
            self.last_call_throws = poly_cand
                .subst_throws
                .iter()
                .inspect(|t| self.sema.signature_dependencies.push(t.internal_symbol()))
                .filter(|t| crate::sema::env::is_checked_exception(self.table, t))
                .cloned()
                .collect();
            return Some((res, poly_ret));
        }

        // First type-check non-poly arguments once; poly arguments (lambdas/method refs/diamond)
        // AND generic method calls with unconstrained inference vars or poly args are checked
        // with the winning candidate's formal parameter types!
        let mut initial_arg_types: smallvec::SmallVec<Option<Type>, 4> =
            smallvec::SmallVec::with_capacity(args.len());
        let mut speculative_poly_types: Option<smallvec::SmallVec<Option<Type>, 4>> = None;
        let mut incompatible_switch = false;
        for (i, &a) in args.iter().enumerate() {
            if is_poly_expr(self.arena, a) {
                // With a single fixed target, no overload or inference step can
                // change the switch's target. Attribute its arms once, allowing
                // loose invocation conversions but never assignment narrowing.
                // Retrying the winner here doubles the work at each nesting level.
                if let [only] = candidates
                    && only.symbol.type_params.is_empty()
                    && !only.symbol.is_varargs()
                    && only.subst_params.len() == args.len()
                    && let Some(formal) = only.subst_params.get(i)
                    && !matches!(formal, Type::Error | Type::TypeVar(_))
                    && matches!(
                        self.arena.expr(strip_parens(self.arena, a)).kind,
                        ExprKind::Switch(_)
                    )
                {
                    let before = self.diagnostics.items().len();
                    let saved = self.invocation_switch.replace(1);
                    let ty = self.check_expr(a, Some(formal));
                    self.invocation_switch = saved;
                    let arm_failed = self
                        .diagnostics
                        .items()
                        .iter()
                        .skip(before)
                        .any(|d| d.severity == crate::diagnostic::Severity::Error);
                    if arm_failed {
                        incompatible_switch = true;
                        let only_switch_mismatch = self
                            .diagnostics
                            .items()
                            .iter()
                            .skip(before)
                            .filter(|d| d.severity == crate::diagnostic::Severity::Error)
                            .all(|d| d.message == "incompatible switch result");
                        let standalone = only_switch_mismatch
                            .then(|| {
                                let sw_span =
                                    match &self.arena.expr(strip_parens(self.arena, a)).kind {
                                        ExprKind::Switch(sw) => sw.span,
                                        _ => return None,
                                    };
                                let arms = self.switch_results.get(&sw_span)?;
                                let s = self.standalone_switch_type(arms);
                                (!s.is_error() && s != *formal).then_some(s)
                            })
                            .flatten();
                        if let Some(s) = standalone {
                            self.diagnostics.truncate(before);
                            initial_arg_types.push(Some(s));
                        } else {
                            initial_arg_types.push(Some(Type::Error));
                        }
                    } else {
                        initial_arg_types.push(Some(ty));
                    }
                    continue;
                }
                initial_arg_types.push(None);
            } else {
                let stripped_a = strip_parens(self.arena, a);
                let is_call = matches!(
                    &self.arena.expr(stripped_a).kind,
                    ExprKind::MethodCall(mc_id) if self.arena.method_call(*mc_id).type_args.is_empty()
                );
                let diag_before = self.diagnostics.items().len();
                let ty = self.check_expr(a, None);
                let reference_conditional = matches!(&self.arena.expr(stripped_a).kind,
                    ExprKind::Conditional { then_expr, else_expr, .. }
                    if self.returns_method_variable(*then_expr) || self.returns_method_variable(*else_expr)
                        || self.poly_inferred_exprs.contains(&strip_parens(self.arena, *then_expr))
                        || self.poly_inferred_exprs.contains(&strip_parens(self.arena, *else_expr)));
                if reference_conditional
                    || is_call
                        && (self.poly_inferred_exprs.contains(&stripped_a)
                            || (self.diagnostics.items().len() > diag_before
                                && call_has_poly_arg(self.arena, stripped_a)))
                {
                    if self.diagnostics.items().len() > diag_before {
                        self.diagnostics.truncate(diag_before);
                    }
                    let spec = speculative_poly_types
                        .get_or_insert_with(|| std::iter::repeat_n(None, args.len()).collect());
                    if let Some(slot) = spec.get_mut(i) {
                        *slot = Some(ty);
                    }
                    initial_arg_types.push(None);
                } else {
                    initial_arg_types.push(Some(ty));
                }
            }
        }

        let mut rechecked_calls = smallvec::SmallVec::<usize, 2>::new();
        // Run JLS §15.12 3 phases: 0 = strict (no boxing, no varargs), 1 = loose (boxing, no varargs), 2 = varargs.
        let last_phase = if self.version.supports_generics() {
            2u8
        } else {
            0
        };
        for phase in 0..=last_phase {
            if incompatible_switch {
                break;
            }
            let mut matches: smallvec::SmallVec<MatchedCandidate<'_>, 2> =
                smallvec::SmallVec::new();
            for cand in candidates {
                let is_varargs = cand.symbol.is_varargs();
                if phase < 2 {
                    if cand.subst_params.len() != args.len() {
                        continue;
                    }
                } else if !is_varargs || args.len() + 1 < cand.subst_params.len() {
                    continue;
                }

                let has_method_tps = !cand.symbol.type_params.is_empty();
                if has_method_tps
                    && !explicit_targs.is_empty()
                    && explicit_targs.len() != cand.symbol.type_params.len()
                {
                    continue;
                }
                // JLS §5.1.10 / §15.12.2: capture-convert top-level wildcard arguments at positions
                // where the candidate's formal parameter expects an `Exact` inference variable.
                let captured_args: Option<smallvec::SmallVec<Option<Type>, 4>> = (has_method_tps
                    && explicit_targs.is_empty()
                    && initial_arg_types.iter().any(|opt| {
                        matches!(
                            opt,
                            Some(Type::Class(ct))
                                if !ct.is_raw
                                    && ct.args.iter().any(|a| matches!(a, TypeArg::Wildcard { .. }))
                        )
                    }))
                .then(|| {
                    initial_arg_types
                        .iter()
                        .enumerate()
                        .map(|(idx, opt)| {
                            opt.as_ref().map(|t| {
                                let fp = if phase == 2 && idx + 1 >= cand.subst_params.len() {
                                    cand.subst_params.last().map(|last| match last {
                                        Type::Array(e) => e.as_ref(),
                                        other => other,
                                    })
                                } else {
                                    cand.subst_params.get(idx)
                                };
                                fp.map_or_else(
                                    || t.clone(),
                                    |f| capture_args_for_formal(self.table, t, f),
                                )
                            })
                        })
                        .collect()
                });
                let effective_args = captured_args.as_deref().unwrap_or(&initial_arg_types);

                // Infer method type parameters only when the candidate actually declares them.
                let (m_subst, m_unconstrained) = if has_method_tps {
                    self.infer_method_type_args_ext(
                        cand,
                        explicit_targs,
                        effective_args,
                        expected,
                        phase == 2,
                    )
                } else {
                    (AHashMap::new(), AHashSet::new())
                };
                // Validate argument constraints in every invocation phase, including
                // calls with a single candidate (JLS 18.5.1).
                if has_method_tps {
                    let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                        cand.symbol.type_params.iter().map(|tp| tp.name).collect();
                    let mut bounds_ok = true;
                    for tp in &cand.symbol.type_params {
                        if m_unconstrained.contains(&tp.name) {
                            continue;
                        }
                        let appears_in_param = cand
                            .subst_params
                            .iter()
                            .any(|fp| type_contains_tagged_var(fp, tp.name, METHOD_TYPE_VAR_TAG));
                        let direct_return_only = explicit_targs.is_empty()
                            && !appears_in_param
                            && matches!(
                                &cand.subst_return,
                                Type::TypeVar(tv)
                                    if tv.name == tp.name && tv.owner == METHOD_TYPE_VAR_TAG
                            );
                        if let Some(inferred) = m_subst.get(&tp.name)
                            && !inferred.is_error()
                            && !matches!(inferred, Type::Null)
                        {
                            for b in &tp.bounds {
                                let tagged_b = b.tag_type_vars_scoped(
                                    &m_tp_names,
                                    Some(METHOD_TYPE_VAR_TAG),
                                    METHOD_TYPE_VAR_TAG,
                                );
                                let bound = substitute_unconstrained_to_wildcards(
                                    &tagged_b,
                                    &m_subst,
                                    &m_unconstrained,
                                );
                                if !bound.is_object() && !bound.is_error() {
                                    let ok_bound = if direct_return_only {
                                        // Return-only `<T extends A> T get()` under target `B`:
                                        // JLS §18.4 allows `glb(A, B)` whenever `A` and `B` are cast-compatible
                                        // (e.g. two interfaces), while rejecting disjoint classes (`String` vs `Number`).
                                        is_subtype_unchecked(self.table, &inferred.boxed(), &bound)
                                            || is_castable(self.table, &inferred.boxed(), &bound)
                                    } else {
                                        is_subtype_unchecked(self.table, &inferred.boxed(), &bound)
                                    };
                                    if !ok_bound {
                                        bounds_ok = false;
                                        break;
                                    }
                                }
                            }
                            if !bounds_ok {
                                break;
                            }
                        }
                    }
                    if !bounds_ok {
                        continue;
                    }
                }
                let inst_params_owned: Option<Vec<Type>> = (!m_subst.is_empty()).then(|| {
                    cand.subst_params
                        .iter()
                        .map(|p| p.substitute_for_owner(&m_subst, METHOD_TYPE_VAR_TAG))
                        .collect()
                });
                let check_params: &[Type] =
                    inst_params_owned.as_deref().unwrap_or(&cand.subst_params);

                // In Phase 2 (varargs), borrow the element type during compatibility checks.
                let varargs_elem_ref: Option<&Type> = if phase == 2 {
                    check_params.last().map(|last| match last {
                        Type::Array(e) => e.as_ref(),
                        other => other,
                    })
                } else {
                    None
                };
                let mut ok = true;
                for (i, arg_opt) in effective_args.iter().enumerate() {
                    let formal: &Type = if phase == 2 && i >= check_params.len() - 1 {
                        varargs_elem_ref?
                    } else {
                        check_params.get(i)?
                    };

                    if let Some(actual) = arg_opt {
                        let mut compat = if phase == 0 {
                            is_subtype_unchecked(self.table, actual, formal)
                        } else {
                            is_assignable(self.table, formal, actual)
                        };
                        // JLS §5.1.10 capture conversion for wildcard arguments passed to generic method
                        // type parameter slots (e.g. `GathererOp.of(this, Gatherer<? super P_OUT, ?, R>)`).
                        if !compat && has_method_tps {
                            let orig_fp =
                                if phase == 2 && i >= cand.subst_params.len().saturating_sub(1) {
                                    cand.subst_params.last().map(|last| match last {
                                        Type::Array(e) => e.as_ref(),
                                        other => other,
                                    })
                                } else {
                                    cand.subst_params.get(i)
                                };
                            if let Some(ofp) = orig_fp
                                && wildcard_capture_compatible(
                                    self.table,
                                    actual,
                                    ofp,
                                    formal,
                                    &cand.symbol.type_params,
                                    &cand.subst_params,
                                    i,
                                    &initial_arg_types,
                                )
                            {
                                compat = true;
                            }
                        }
                        // JLS §15.12.2: a generic method invocation argument (e.g. `List.of()`, `Set.of()`,
                        // `List.nil()`, `DynamicConstantDesc.ofNamed(...)`, `castingIdentity()`) is a poly
                        // expression whose inferred type arguments depend on the formal parameter target type!
                        if !compat
                            && let Some(&arg_expr) = args.get(i)
                            && is_poly_invocation_arg(self.arena, arg_expr)
                            && is_erased_compatible(self.table, actual, formal)
                        {
                            let saved_diag_len = self.diagnostics.items().len();
                            let saved_type = self.sema.get_type(arg_expr).clone();
                            let saved_res = self.sema.get_resolution(arg_expr).cloned();
                            if call_has_poly_arg(self.arena, arg_expr)
                                && !rechecked_calls.contains(&i)
                            {
                                rechecked_calls.push(i);
                            }
                            let rechecked = self.with_suppressed_suggestions(|this| {
                                this.check_expr(arg_expr, Some(formal))
                            });
                            let recheck_ok = self.diagnostics.items().len() == saved_diag_len
                                && if phase == 0 {
                                    is_subtype(self.table, &rechecked, formal)
                                } else {
                                    is_assignable(self.table, formal, &rechecked)
                                };
                            self.diagnostics.truncate(saved_diag_len);
                            self.sema.set_type(arg_expr, saved_type);
                            if let Some(res) = saved_res {
                                self.sema.set_resolution(arg_expr, res);
                            }
                            if recheck_ok {
                                compat = true;
                            }
                        }
                        if !compat {
                            ok = false;
                            break;
                        }
                    } else if let Some(Some(spec_ty)) =
                        speculative_poly_types.as_ref().and_then(|s| s.get(i))
                    {
                        // Poly generic call whose return type depends on target (e.g. `wrapSink`,
                        // `emptySpliterator`, `defaultInitializer`, `Collectors.toMap`): check erased
                        // return type compatibility so overloads like `erasure(Type)` vs `erasure(List)` disambiguate!
                        let accepts = |actual: &Type| {
                            if phase == 0 && (actual.is_primitive() || formal.is_primitive()) {
                                is_subtype_unchecked(self.table, actual, formal)
                            } else {
                                is_erased_compatible(self.table, actual, formal)
                            }
                        };
                        // In an invocation context each arm of a poly conditional must
                        // fit the candidate. Its standalone LUB can lose a concrete arm.
                        let arg = strip_parens(self.arena, *args.get(i)?);
                        let compatible = match &self.arena.expr(arg).kind {
                            ExprKind::Conditional {
                                then_expr,
                                else_expr,
                                ..
                            } => {
                                accepts(self.sema.get_type(*then_expr))
                                    && accepts(self.sema.get_type(*else_expr))
                            }
                            // The standalone type of <T extends Base> T get() is Base.
                            // A more specific target can still constrain T in this invocation.
                            _ => {
                                accepts(spec_ty)
                                    || (self.returns_method_variable(arg)
                                        && is_subtype(self.table, formal, spec_ty))
                            }
                        };
                        if !spec_ty.is_error() && !compatible {
                            ok = false;
                            break;
                        }
                    } else if let Some(&arg_expr) = args.get(i) {
                        // Poly expression (lambda / method ref): keep method inference variables
                        // not constrained by non-poly arguments open as `METHOD_TYPE_VAR_TAG` so
                        // pertinence checks never reject poly args against return-target or upper-bound
                        // defaults (e.g. `<T extends Number> T apply(Supplier<T>)` with `() -> "str"`).
                        let open_formal = if has_method_tps && explicit_targs.is_empty() {
                            let orig_fp =
                                if phase == 2 && i >= cand.subst_params.len().saturating_sub(1) {
                                    cand.subst_params.last().map(|last| match last {
                                        Type::Array(e) => e.as_ref(),
                                        other => other,
                                    })
                                } else {
                                    cand.subst_params.get(i)
                                };
                            orig_fp.map(|fp| {
                                // A lambda result supplies another lower bound on T.
                                // Earlier arguments alone cannot fix that return type.
                                let open_return = if matches!(
                                    self.arena.expr(strip_parens(self.arena, arg_expr)).kind,
                                    ExprKind::Lambda(_)
                                ) && let Some(ft) =
                                    self.table.resolve_functional_interface(fp)
                                    && let Type::TypeVar(tv) = ft.sam_return_type
                                    && tv.owner == METHOD_TYPE_VAR_TAG
                                {
                                    Some(tv.name)
                                } else {
                                    None
                                };
                                let arg_constrained_map: AHashMap<Symbol, Type> = m_subst
                                    .iter()
                                    .filter(|(k, _)| {
                                        open_return != Some(**k)
                                            && !m_unconstrained.contains(*k)
                                            && effective_args.iter().enumerate().any(|(j, a)| {
                                                let fp_j = if phase == 2
                                                    && j >= cand
                                                        .subst_params
                                                        .len()
                                                        .saturating_sub(1)
                                                {
                                                    cand.subst_params.last()
                                                } else {
                                                    cand.subst_params.get(j)
                                                };
                                                a.is_some()
                                                    && fp_j.is_some_and(|p| {
                                                        type_contains_tagged_var(
                                                            p,
                                                            **k,
                                                            METHOD_TYPE_VAR_TAG,
                                                        )
                                                    })
                                            })
                                    })
                                    .map(|(k, v)| (*k, v.clone()))
                                    .collect();
                                fp.substitute_for_owner(&arg_constrained_map, METHOD_TYPE_VAR_TAG)
                            })
                        } else {
                            None
                        };
                        let check_formal = open_formal.as_ref().unwrap_or(formal);
                        if !self.is_poly_compatible(arg_expr, check_formal, phase) {
                            ok = false;
                            break;
                        }
                    }
                }

                if ok {
                    let varargs_elem = varargs_elem_ref.cloned();
                    let instantiated_params =
                        inst_params_owned.unwrap_or_else(|| cand.subst_params.clone());
                    let instantiated_ret = if m_subst.is_empty() {
                        cand.subst_return.clone()
                    } else {
                        cand.subst_return
                            .substitute_for_owner(&m_subst, METHOD_TYPE_VAR_TAG)
                    };
                    matches.push((cand, instantiated_params, instantiated_ret, varargs_elem));
                }
            }

            if !matches.is_empty() {
                // JLS §15.12.2.1 / §15.27.2: disambiguate void-compatible vs value-compatible lambdas
                // (e.g. `ExecutorService.submit(Runnable)` vs `submit(Callable<T>)` on `() -> voidMethod()`).
                if matches.len() > 1 {
                    self.filter_matches_by_lambda_return_kind(&mut matches, args);
                }
                let has_error_arg = initial_arg_types
                    .iter()
                    .any(|o| o.as_ref().is_some_and(Type::is_error));
                let chosen_idx = match select_most_specific(
                    self.table,
                    &matches,
                    phase == 2,
                    args,
                    |arg, a, b| self.functional_more_specific(arg, a, b),
                ) {
                    Ok(idx) => idx,
                    Err((i1, i2)) => {
                        if !has_error_arg
                            && let (Some((c1, _, _, _)), Some((c2, _, _, _))) =
                                (matches.get(i1), matches.get(i2))
                        {
                            let mname = if c1.symbol.is_constructor() {
                                c1.symbol
                                    .owner
                                    .rsplit(['/', '$'])
                                    .next()
                                    .unwrap_or(c1.symbol.owner.as_str())
                            } else {
                                c1.symbol.name.as_str()
                            };
                            let p1 = c1
                                .subst_params
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(",");
                            let p2 = c2
                                .subst_params
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(",");
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::OVERLOAD,
                                span,
                                format!("reference to {mname} is ambiguous"),
                            )
                            .with_detail(format!(
                                "both method {mname}({p1}) in {} and method {mname}({p2}) in {} match",
                                c1.symbol.owner.replace(['/', '$'], "."),
                                c2.symbol.owner.replace(['/', '$'], "."),
                            ))
                            .with_help(
                                "cast one or more arguments to the desired parameter type to disambiguate",
                            );
                            if !c1.symbol.span.file.is_synthetic() && c1.symbol.span != span {
                                diag = diag.with_label(Label::secondary(
                                    c1.symbol.span,
                                    format!(
                                        "first matching candidate `{mname}({p1})` declared here"
                                    ),
                                ));
                            }
                            if !c2.symbol.span.file.is_synthetic()
                                && c2.symbol.span != span
                                && c2.symbol.span != c1.symbol.span
                            {
                                diag = diag.with_label(Label::secondary(
                                    c2.symbol.span,
                                    format!(
                                        "second matching candidate `{mname}({p2})` declared here"
                                    ),
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                        i1
                    }
                };
                let (cand, mut inst_params, mut inst_ret, varargs_elem) =
                    matches.swap_remove(chosen_idx);

                // Re-check poly invocation arguments & lambdas/method refs with target types, then re-infer!
                // Capture-convert wildcard arguments once for the winning candidate and carry those
                // captured types through `refined_arg_types`, `cur_subst`, and post-poly re-inference
                // so poly arguments cannot widen away capture variables (JLS §5.1.10 / §18.5.2).
                let mut active_varargs_elem = varargs_elem;
                let winner_args: smallvec::SmallVec<Option<Type>, 4> = if !cand
                    .symbol
                    .type_params
                    .is_empty()
                    && explicit_targs.is_empty()
                    && initial_arg_types.iter().any(|opt| {
                        matches!(
                            opt,
                            Some(Type::Class(ct))
                                if !ct.is_raw
                                    && ct.args.iter().any(|a| matches!(a, TypeArg::Wildcard { .. }))
                        )
                    }) {
                    initial_arg_types
                        .iter()
                        .enumerate()
                        .map(|(idx, opt)| {
                            opt.as_ref().map(|t| {
                                let fp = if active_varargs_elem.is_some()
                                    && idx + 1 >= cand.subst_params.len()
                                {
                                    cand.subst_params.last().map(|last| match last {
                                        Type::Array(e) => e.as_ref(),
                                        other => other,
                                    })
                                } else {
                                    cand.subst_params.get(idx)
                                };
                                fp.map_or_else(
                                    || t.clone(),
                                    |f| capture_args_for_formal(self.table, t, f),
                                )
                            })
                        })
                        .collect()
                } else {
                    initial_arg_types.clone()
                };
                let mut refined_arg_types: smallvec::SmallVec<Option<Type>, 4> =
                    winner_args.clone();
                let mut poly_constrained = false;
                let mut poly_return_constraints: Vec<(Type, Type)> = Vec::new();
                let mut earlier_lambda_diags: Vec<(usize, usize, Type)> = Vec::new();
                let (mut cur_subst, mut cur_unconstrained) = if cand.symbol.type_params.is_empty() {
                    (AHashMap::new(), AHashSet::new())
                } else {
                    self.infer_method_type_args_ext(
                        cand,
                        explicit_targs,
                        &winner_args,
                        expected,
                        active_varargs_elem.is_some(),
                    )
                };
                if !cur_subst.is_empty() {
                    inst_params = cand
                        .subst_params
                        .iter()
                        .map(|p| p.substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG))
                        .collect();
                    inst_ret = cand
                        .subst_return
                        .substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG);
                    if active_varargs_elem.is_some() {
                        active_varargs_elem = inst_params.last().map(|last| match last {
                            Type::Array(e) => e.as_ref().clone(),
                            other => other.clone(),
                        });
                    }
                }

                for (i, arg_opt) in initial_arg_types.iter().enumerate() {
                    let Some(&arg_expr) = args.get(i) else {
                        continue;
                    };
                    if arg_opt.is_some() {
                        if !matches!(
                            self.arena.expr(arg_expr).kind,
                            ExprKind::MethodCall(_)
                                | ExprKind::NewClass(_)
                                | ExprKind::Conditional { .. }
                        ) {
                            continue;
                        }
                        let formal_ref =
                            if active_varargs_elem.is_some() && i >= inst_params.len() - 1 {
                                active_varargs_elem.as_ref()
                            } else {
                                inst_params.get(i)
                            };
                        if !matches!(formal_ref, Some(Type::Class(fc)) if !fc.args.is_empty()) {
                            // A speculative overload check can leave nested lambdas
                            // attributed to a rejected return type. Restore the
                            // selected target, even for a non-generic parameter.
                            if rechecked_calls.contains(&i) {
                                let _ = self.check_expr(arg_expr, formal_ref);
                            }
                            continue;
                        }
                    }
                    let formal = if active_varargs_elem.is_some() && i >= inst_params.len() - 1 {
                        active_varargs_elem.clone().unwrap_or_else(Type::object)
                    } else {
                        inst_params.get(i).cloned().unwrap_or_else(Type::object)
                    };
                    if arg_opt.is_none() {
                        let orig_fp = if active_varargs_elem.is_some()
                            && i >= cand.subst_params.len().saturating_sub(1)
                        {
                            cand.subst_params.last().map(|last| match last {
                                Type::Array(e) => e.as_ref(),
                                other => other,
                            })
                        } else {
                            cand.subst_params.get(i)
                        };
                        let stripped = strip_parens(self.arena, arg_expr);
                        let stripped_expr = self.arena.expr(stripped);
                        // JLS §18.2.1.3: For an exact method reference (single matching overload) passed
                        // to a generic method whose SAM parameter types contain unconstrained inference
                        // variables (e.g. `packageAction(this::prepareConfigFiles)`), infer those
                        // inference variables from the referenced method's declared parameter types!
                        let mut formal_for_arg = formal;
                        if matches!(stripped_expr.kind, ExprKind::MethodRef(_))
                            && !cur_unconstrained.is_empty()
                            && let Some(ofp) = orig_fp
                            && let Some(orig_ft) = self.table.resolve_functional_interface(ofp)
                            && orig_ft.sam_param_types.iter().any(|sp| {
                                cur_unconstrained.iter().any(|&v| type_mentions_var(sp, v))
                            })
                            && let Some(MethodRefSignature { param_pairs, .. }) =
                                self.exact_method_ref_signature(stripped, &orig_ft.sam_param_types)
                        {
                            let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                                cand.symbol.type_params.iter().map(|tp| tp.name).collect();
                            let mut ctx =
                                InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
                                    (
                                        tp.name,
                                        tp.upper_bound().tag_type_vars_scoped(
                                            &m_tp_names,
                                            Some(METHOD_TYPE_VAR_TAG),
                                            METHOD_TYPE_VAR_TAG,
                                        ),
                                    )
                                }))
                                .with_owner_filter(METHOD_TYPE_VAR_TAG);
                            for (actual_p, formal_p) in &param_pairs {
                                ctx.constrain_subtype(self.table, actual_p, formal_p);
                            }
                            for (actual_r, formal_r) in &poly_return_constraints {
                                ctx.constrain_subtype(self.table, actual_r, formal_r);
                            }
                            if let Some(exp) = expected {
                                ctx.constrain_return(self.table, &cand.subst_return, exp);
                            }
                            ctx.incorporate_bounds(self.table);
                            let solved = ctx.resolve(self.table);
                            let updated_formal =
                                ofp.substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG);
                            if updated_formal != formal_for_arg {
                                formal_for_arg = updated_formal;
                                for pair in param_pairs {
                                    poly_return_constraints.push(pair);
                                }
                                poly_constrained = true;
                            }
                        }
                        // For nested poly method calls (`stream.collect(Collectors.toMap(...))`) AND
                        // lambdas whose SAM return type contains unconstrained inference variables
                        // (e.g. `thenCompose(r -> ...)` -> `CompletionStage<?>`, `docFinder.search(..., m -> ...)`
                        // -> `Result<?>`), replace unconstrained method type variables with `?` so inner
                        // generic calls aren't falsely locked to `Object`!
                        let nested_poly = matches!(
                            stripped_expr.kind,
                            ExprKind::MethodCall(_) | ExprKind::Conditional { .. }
                        );
                        let target_for_arg = if nested_poly
                            && !cur_unconstrained.is_empty()
                            && let Some(ofp) = orig_fp
                        {
                            substitute_unconstrained_to_wildcards(
                                ofp,
                                &cur_subst,
                                &cur_unconstrained,
                            )
                        } else if matches!(stripped_expr.kind, ExprKind::Lambda(_))
                            && !cur_unconstrained.is_empty()
                            && let Some(ofp) = orig_fp
                        {
                            // Keep SAM parameter types concrete (e.g. `BiConsumer<T, Consumer<R>>`
                            // in `Stream.mapMulti`); only widen inference variables that do not
                            // appear in SAM parameter types.
                            let safe_open: AHashSet<Symbol> = if let Some(orig_ft) =
                                self.table.resolve_functional_interface(ofp)
                            {
                                cur_unconstrained
                                    .iter()
                                    .copied()
                                    .filter(|&v| {
                                        !orig_ft
                                            .sam_param_types
                                            .iter()
                                            .any(|sp| type_mentions_var(sp, v))
                                    })
                                    .collect()
                            } else {
                                cur_unconstrained.clone()
                            };
                            if safe_open.is_empty() {
                                formal_for_arg.clone()
                            } else {
                                substitute_unconstrained_to_wildcards(ofp, &cur_subst, &safe_open)
                            }
                        } else {
                            formal_for_arg.clone()
                        };
                        let is_generic_lambda_arg =
                            matches!(stripped_expr.kind, ExprKind::Lambda(_))
                                && !cand.symbol.type_params.is_empty()
                                && explicit_targs.is_empty();
                        let prev_lambda_ret_override = if matches!(
                            stripped_expr.kind,
                            ExprKind::Lambda(_) | ExprKind::MethodRef(_)
                        ) && !cur_unconstrained.is_empty()
                            && let Some(ofp) = orig_fp
                            && let Some(orig_ft) = self.table.resolve_functional_interface(ofp)
                            && cur_unconstrained
                                .iter()
                                .any(|&v| type_mentions_var(&orig_ft.sam_return_type, v))
                        {
                            let wild_ret = match &orig_ft.sam_return_type {
                                Type::TypeVar(tv)
                                    if tv.owner == METHOD_TYPE_VAR_TAG
                                        && cur_unconstrained.contains(&tv.name) =>
                                {
                                    if cur_unconstrained
                                        .iter()
                                        .any(|&v| type_mentions_var(&tv.upper_bound, v))
                                    {
                                        tv.upper_bound.erasure()
                                    } else {
                                        tv.upper_bound
                                            .substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG)
                                    }
                                }
                                other => substitute_unconstrained_to_wildcards(
                                    other,
                                    &cur_subst,
                                    &cur_unconstrained,
                                ),
                            };
                            Some(self.lambda_ret_override.replace(wild_ret))
                        } else {
                            None
                        };
                        let saved_diag_len = self.diagnostics.items().len();
                        let poly_ty = self.check_expr(arg_expr, Some(&target_for_arg));
                        if let Some(prev_ov) = prev_lambda_ret_override {
                            self.lambda_ret_override = prev_ov;
                        }
                        if is_generic_lambda_arg && self.diagnostics.items().len() > saved_diag_len
                        {
                            earlier_lambda_diags.push((i, saved_diag_len, formal_for_arg.clone()));
                        }
                        if cand.symbol.type_params.is_empty() || !explicit_targs.is_empty() {
                            continue;
                        }
                        let Some(orig_fp) = orig_fp else {
                            continue;
                        };
                        let mut step_constrained = false;
                        if self.sema.lambda_targets.contains_key(&stripped) {
                            if let Some(orig_ft) = self.table.resolve_functional_interface(orig_fp)
                            {
                                // JLS §18.2.1.2: an explicitly typed lambda's declared parameter
                                // types constrain inference variables in the SAM parameter types
                                // (e.g. `Comparator.comparing((Plugin p) -> ...)` infers `T = Plugin`).
                                if let ExprKind::Lambda(lam) = &stripped_expr.kind
                                    && let LambdaParams::Typed(ps) = &lam.params
                                {
                                    for (p, orig_sam_p) in
                                        ps.iter().zip(orig_ft.sam_param_types.iter())
                                    {
                                        if matches!(p.ty, TypeRef::Var(_)) {
                                            continue;
                                        }
                                        let mut p_ty = self.resolve_local_or_type_ref(&p.ty);
                                        if p.is_varargs {
                                            p_ty = Type::Array(Arc::new(p_ty));
                                        }
                                        if !p_ty.is_error() {
                                            poly_return_constraints
                                                .push((p_ty, orig_sam_p.clone()));
                                            poly_constrained = true;
                                            step_constrained = true;
                                        }
                                    }
                                }
                                if let Some(actual_r) = self.infer_lambda_body_return_type(stripped)
                                {
                                    let projected_r = upward_project_captures(&actual_r);
                                    let cap_r = capture_args_for_formal(
                                        self.table,
                                        &projected_r,
                                        &orig_ft.sam_return_type,
                                    );
                                    poly_return_constraints.push((cap_r, orig_ft.sam_return_type));
                                    poly_constrained = true;
                                    step_constrained = true;
                                }
                                if orig_ft.sam_throws.iter().any(is_inferred_exception)
                                    && constrain_sam_exceptions(
                                        self.table,
                                        &orig_ft.sam_throws,
                                        &self.collect_lambda_thrown_checked(stripped),
                                        &mut poly_return_constraints,
                                    )
                                {
                                    poly_constrained = true;
                                    step_constrained = true;
                                }
                            }
                        } else if let Some(mrt) =
                            self.sema.method_ref_targets.get(&stripped).cloned()
                            && let Some(orig_ft) = self.table.resolve_functional_interface(orig_fp)
                        {
                            poly_return_constraints
                                .push((mrt.implementation_return, orig_ft.sam_return_type));
                            constrain_sam_exceptions(
                                self.table,
                                &orig_ft.sam_throws,
                                &mrt.target_throws,
                                &mut poly_return_constraints,
                            );
                            // JLS §18.2.1: an unbound instance method reference `C::m` (e.g.
                            // `Comparator.comparing(WindowsVersion::majorOSVersion)`) constrains an
                            // unconstrained 1st SAM parameter `T` from the receiver class `C`
                            // (skip raw generic receivers like `Map.Entry::getKey` so outer `.collect`
                            // still supplies concrete `Map.Entry<K, V>`!).
                            if matches!(mrt.kind, MethodRefKind::UnboundInstance)
                                && let Some(orig_first) = orig_ft.sam_param_types.first()
                                && cur_unconstrained
                                    .iter()
                                    .any(|&v| type_mentions_var(orig_first, v))
                            {
                                let recv_constraint = if let ExprKind::MethodRef(mr) =
                                    &stripped_expr.kind
                                    && let MethodRefReceiver::Type(tr) = &mr.receiver
                                {
                                    self.resolve_local_or_type_ref(tr)
                                } else {
                                    Type::class(mrt.owner)
                                };
                                let is_raw_generic = matches!(
                                    &recv_constraint,
                                    Type::Class(ct)
                                        if ct.is_raw
                                            || (ct.args.is_empty()
                                                && self
                                                    .table
                                                    .get_class(&ct.internal_name)
                                                    .is_some_and(|c| !c.type_params.is_empty()))
                                );
                                if !is_raw_generic {
                                    poly_return_constraints
                                        .push((recv_constraint, orig_first.clone()));
                                }
                            }
                            poly_constrained = true;
                            step_constrained = true;
                        } else if let ExprKind::Switch(sw) = &stripped_expr.kind
                            && let Some(results) = self.switch_results.get(&sw.span)
                        {
                            // JLS 18.2.1 reduces a poly switch into one constraint
                            // per result. The provisional target is not a lower bound.
                            for (_, ty) in results {
                                poly_return_constraints.push((ty.boxed(), orig_fp.clone()));
                            }
                            poly_constrained = true;
                            step_constrained = true;
                        } else if let ExprKind::Conditional {
                            then_expr,
                            else_expr,
                            ..
                        } = &stripped_expr.kind
                        {
                            // A target-dependent arm (e.g. Optional.empty()) supplies
                            // no independent constraint when the other arm is concrete.
                            let open = |id| {
                                self.poly_inferred_exprs
                                    .contains(&strip_parens(self.arena, id))
                            };
                            for (id, other) in [(*then_expr, *else_expr), (*else_expr, *then_expr)]
                            {
                                if open(id) && !open(other) {
                                    continue;
                                }
                                poly_return_constraints
                                    .push((self.sema.get_type(id).boxed(), orig_fp.clone()));
                            }
                            poly_constrained = true;
                            step_constrained = true;
                        } else if let Some(slot) = refined_arg_types.get_mut(i) {
                            *slot = Some(poly_ty);
                            poly_constrained = true;
                            step_constrained = true;
                        }
                        // JLS §18.5.2 sequential poly-arg inference: immediately propagate newly inferred
                        // type variables (e.g. `() -> new int[1]` -> `A = int[]`, `thenCompose` -> `U = Void`)!
                        if step_constrained && (i + 1 < args.len() || is_generic_lambda_arg) {
                            let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                                cand.symbol.type_params.iter().map(|tp| tp.name).collect();
                            let mut ctx =
                                InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
                                    (
                                        tp.name,
                                        tp.upper_bound().tag_type_vars_scoped(
                                            &m_tp_names,
                                            Some(METHOD_TYPE_VAR_TAG),
                                            METHOD_TYPE_VAR_TAG,
                                        ),
                                    )
                                }))
                                .with_owner_filter(METHOD_TYPE_VAR_TAG);
                            for (j, r_opt) in refined_arg_types.iter().enumerate() {
                                if let Some(actual) = r_opt {
                                    let fp = if active_varargs_elem.is_some()
                                        && j + 1 >= cand.subst_params.len()
                                    {
                                        cand.subst_params.last().map(|last| match last {
                                            Type::Array(e) => e.as_ref(),
                                            other => other,
                                        })
                                    } else {
                                        cand.subst_params.get(j)
                                    };
                                    if let Some(fp) = fp {
                                        ctx.constrain_subtype(self.table, actual, fp);
                                    }
                                }
                            }
                            for (actual_r, formal_r) in &poly_return_constraints {
                                ctx.constrain_subtype(self.table, actual_r, formal_r);
                            }
                            if let Some(exp) = expected {
                                ctx.constrain_return(self.table, &cand.subst_return, exp);
                            }
                            ctx.incorporate_bounds(self.table);
                            let solved = ctx.resolve(self.table);
                            cur_unconstrained = cand
                                .symbol
                                .type_params
                                .iter()
                                .filter(|tp| ctx.is_open_var(tp.name))
                                .map(|tp| tp.name)
                                .collect();
                            cur_subst = solved;
                            inst_params = cand
                                .subst_params
                                .iter()
                                .map(|p| p.substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG))
                                .collect();
                            inst_ret = cand
                                .subst_return
                                .substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG);
                            if active_varargs_elem.is_some() {
                                active_varargs_elem = inst_params.last().map(|last| match last {
                                    Type::Array(e) => e.as_ref().clone(),
                                    other => other.clone(),
                                });
                            }
                            // If checking a lambda against pre-poly inferred bounds emitted false errors
                            // (e.g. `CompletionStage<Object>` vs `CompletionStage<Void>`, `JCNoType` vs
                            // `Type`, `AbstractMask<E>` vs `VectorMask<E>`) and re-inference widened the
                            // formal target type, roll back speculative errors and re-check!
                            if is_generic_lambda_arg
                                && self.diagnostics.items().len() > saved_diag_len
                            {
                                let new_formal = if active_varargs_elem.is_some()
                                    && i >= inst_params.len() - 1
                                {
                                    active_varargs_elem.clone().unwrap_or_else(Type::object)
                                } else {
                                    inst_params.get(i).cloned().unwrap_or_else(Type::object)
                                };
                                if new_formal != formal_for_arg {
                                    self.diagnostics.truncate(saved_diag_len);
                                    earlier_lambda_diags.retain(|(idx, _, _)| *idx != i);
                                    let _ = self.check_expr(arg_expr, Some(&new_formal));
                                }
                            }
                        }
                        continue;
                    }
                    if !matches!(
                        self.arena.expr(arg_expr).kind,
                        ExprKind::MethodCall(_)
                            | ExprKind::NewClass(_)
                            | ExprKind::Conditional { .. }
                    ) {
                        continue;
                    }
                    let Type::Class(fc) = &formal else {
                        continue;
                    };
                    if fc.args.is_empty() {
                        continue;
                    }
                    let refined_formal = self
                        .refine_poly_arg_formal(cand, i, expected)
                        .or_else(|| {
                            if call_has_poly_arg(self.arena, arg_expr)
                                && !cur_unconstrained.is_empty()
                            {
                                cand.subst_params.get(i).map(|ofp| {
                                    substitute_unconstrained_to_wildcards(
                                        ofp,
                                        &cur_subst,
                                        &cur_unconstrained,
                                    )
                                })
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| formal.clone());
                    if arg_opt.as_ref() == Some(&refined_formal) {
                        continue;
                    }
                    let saved_diag_len = self.diagnostics.items().len();
                    let saved_type = self.sema.get_type(arg_expr).clone();
                    let saved_res = self.sema.get_resolution(arg_expr).cloned();
                    let refined_ty = self.with_suppressed_suggestions(|this| {
                        this.check_expr(arg_expr, Some(&refined_formal))
                    });
                    if self.diagnostics.items().len() == saved_diag_len {
                        if let Some(slot) = refined_arg_types.get_mut(i) {
                            *slot = Some(refined_ty);
                            if !cand.symbol.type_params.is_empty() && explicit_targs.is_empty() {
                                poly_constrained = true;
                            }
                        }
                    } else {
                        // Roll back speculative refinement diagnostics and sema state.
                        self.diagnostics.truncate(saved_diag_len);
                        self.sema.set_type(arg_expr, saved_type);
                        if let Some(res) = saved_res {
                            self.sema.set_resolution(arg_expr, res);
                        }
                    }
                }

                if poly_constrained {
                    let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                        cand.symbol.type_params.iter().map(|tp| tp.name).collect();
                    let mut ctx = InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
                        (
                            tp.name,
                            tp.upper_bound().tag_type_vars_scoped(
                                &m_tp_names,
                                Some(METHOD_TYPE_VAR_TAG),
                                METHOD_TYPE_VAR_TAG,
                            ),
                        )
                    }))
                    .with_owner_filter(METHOD_TYPE_VAR_TAG);
                    for (i, arg_opt) in refined_arg_types.iter().enumerate() {
                        if let Some(actual) = arg_opt {
                            let fp = if active_varargs_elem.is_some()
                                && i + 1 >= cand.subst_params.len()
                            {
                                cand.subst_params.last().map(|last| match last {
                                    Type::Array(e) => e.as_ref(),
                                    other => other,
                                })
                            } else {
                                cand.subst_params.get(i)
                            };
                            if let Some(fp) = fp {
                                ctx.constrain_subtype(self.table, actual, fp);
                            }
                        }
                    }
                    for (actual_r, formal_r) in poly_return_constraints {
                        ctx.constrain_subtype(self.table, &actual_r, &formal_r);
                    }
                    if let Some(exp) = expected {
                        ctx.constrain_return(self.table, &cand.subst_return, exp);
                    }
                    ctx.incorporate_bounds(self.table);
                    cur_unconstrained = cand
                        .symbol
                        .type_params
                        .iter()
                        .filter(|tp| ctx.is_open_var(tp.name))
                        .map(|tp| tp.name)
                        .collect();
                    cur_subst = ctx.resolve(self.table);
                    inst_params = cand
                        .subst_params
                        .iter()
                        .map(|p| p.substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG))
                        .collect();
                    inst_ret = cand
                        .subst_return
                        .substitute_for_owner(&cur_subst, METHOD_TYPE_VAR_TAG);
                    if active_varargs_elem.is_some() {
                        active_varargs_elem = inst_params.last().map(|last| match last {
                            Type::Array(e) => e.as_ref().clone(),
                            other => other.clone(),
                        });
                    }
                    // If an earlier lambda arg emitted errors because a LATER poly arg refined a shared
                    // inference variable (e.g. `Resolve.lookupInvisibleSymbol` where arg 4 refines `S`),
                    // truncate from the earliest stale lambda diagnostic and re-check all poly args from
                    // there BEFORE emitting upper-bound violation diagnostics below!
                    if let Some((first_idx, first_diag_len, old_formal)) =
                        earlier_lambda_diags.first()
                    {
                        let new_formal = inst_params
                            .get(*first_idx)
                            .cloned()
                            .unwrap_or_else(Type::object);
                        if new_formal != *old_formal
                            && self.diagnostics.items().len() > *first_diag_len
                        {
                            self.diagnostics.truncate(*first_diag_len);
                            for (re_i, arg_opt) in initial_arg_types.iter().enumerate() {
                                if re_i >= *first_idx
                                    && arg_opt.is_none()
                                    && let Some(&re_expr) = args.get(re_i)
                                {
                                    let re_formal = if active_varargs_elem.is_some()
                                        && re_i >= inst_params.len() - 1
                                    {
                                        active_varargs_elem.clone().unwrap_or_else(Type::object)
                                    } else {
                                        inst_params.get(re_i).cloned().unwrap_or_else(Type::object)
                                    };
                                    let _ = self.check_expr(re_expr, Some(&re_formal));
                                }
                            }
                        }
                    }
                    // Lambda attribution can begin with an upper bound for an open
                    // return variable. Use the inferred result for the implementation
                    // method and instantiated LambdaMetafactory descriptor.
                    for (&arg, formal) in args.iter().zip(&inst_params) {
                        let id = strip_parens(self.arena, arg);
                        if let Some(target) = self.sema.lambda_targets.get_mut(&id)
                            && let Some(resolved) = self.table.resolve_functional_interface(formal)
                            && resolved.sam_param_types == target.sam_param_types
                            && resolved.sam_return_type != target.sam_return_type
                            && is_subtype(
                                self.table,
                                &resolved.sam_return_type,
                                &target.sam_return_type,
                            )
                        {
                            target.sam_return_type = resolved.sam_return_type;
                            target.instantiated_descriptor = resolved.instantiated_descriptor;
                        }
                    }
                    for tp in &cand.symbol.type_params {
                        if cur_unconstrained.contains(&tp.name) {
                            continue;
                        }
                        if let Some(inferred) = cur_subst.get(&tp.name)
                            && !inferred.is_error()
                            && !matches!(inferred, Type::Null)
                        {
                            for b in &tp.bounds {
                                let tagged_b = b.tag_type_vars_scoped(
                                    &m_tp_names,
                                    Some(METHOD_TYPE_VAR_TAG),
                                    METHOD_TYPE_VAR_TAG,
                                );
                                let bound = substitute_unconstrained_to_wildcards(
                                    &tagged_b,
                                    &cur_subst,
                                    &cur_unconstrained,
                                );
                                if !bound.is_object()
                                    && !bound.is_error()
                                    && !is_subtype_unchecked(self.table, &inferred.boxed(), &bound)
                                {
                                    self.diagnostics.push(
                                        Diagnostic::error(
                                            DiagnosticCode::TYPE_MISMATCH,
                                            span,
                                            format!(
                                                "incompatible types: inferred type {inferred} does not conform to upper bound {bound}"
                                            ),
                                        )
                                        .with_help(format!(
                                            "ensure the inferred type argument for `{}` is a subtype of `{bound}`",
                                            tp.name
                                        )),
                                    );
                                    break;
                                }
                            }
                        }
                    }
                }
                let has_return_only_object_tp = !cand.symbol.type_params.is_empty()
                    && explicit_targs.is_empty()
                    && cand.symbol.type_params.iter().any(|tp| {
                        !cand
                            .subst_params
                            .iter()
                            .any(|p| type_mentions_var(p, tp.name))
                            && cur_subst.get(&tp.name).is_some_and(Type::is_object)
                    });
                if !cand.symbol.type_params.is_empty()
                    && explicit_targs.is_empty()
                    && ((expected.is_none() && !cur_unconstrained.is_empty())
                        || has_return_only_object_tp)
                {
                    self.unconstrained_call = Some(span);
                }

                if !cand.subst_throws.is_empty() {
                    let mut throws_subst = cur_subst;
                    // JLS §18.4: an unconstrained inference variable that appears in `throws`
                    // resolves to `java.lang.RuntimeException` if `RuntimeException` satisfies its
                    // upper bound (e.g. `<E extends Throwable> void sneaky(Throwable t) throws E`).
                    let runtime_ex = Type::runtime_exception();
                    for tp in &cand.symbol.type_params {
                        if cur_unconstrained.contains(&tp.name)
                            && cand
                                .subst_throws
                                .iter()
                                .any(|t| type_mentions_var(t, tp.name))
                            && is_subtype(self.table, &runtime_ex, &tp.upper_bound())
                        {
                            throws_subst.insert(tp.name, runtime_ex.clone());
                        }
                    }
                    self.last_call_throws = cand
                        .subst_throws
                        .iter()
                        .map(|t| {
                            if throws_subst.is_empty() {
                                t.clone()
                            } else {
                                t.substitute_for_owner(&throws_subst, METHOD_TYPE_VAR_TAG)
                            }
                        })
                        // A missing or currently unchecked exception can become checked
                        // after loading a source dependency or editing its superclass.
                        .inspect(|t| self.sema.signature_dependencies.push(t.internal_symbol()))
                        .filter(|t| crate::sema::env::is_checked_exception(self.table, t))
                        .collect();
                }

                if cand.symbol.deprecated && !self.in_deprecated_decl {
                    self.emit_lint_warning(
                        "deprecation",
                        span,
                        format!(
                            "{} in {} has been deprecated",
                            cand.symbol.name,
                            cand.symbol.owner.replace(['/', '$'], ".")
                        ),
                    );
                }
                if let Some(elem_ty) = &active_varargs_elem
                    && !cand.symbol.safe_varargs
                    && is_unchecked_cast_target(elem_ty)
                {
                    self.emit_lint_warning(
                        "unchecked",
                        span,
                        format!(
                            "unchecked generic array creation for varargs parameter of type {elem_ty}[]"
                        ),
                    );
                }

                let res = Resolution::Method(Arc::new(MethodResolution {
                    owner: cand.symbol.owner,
                    name: cand.symbol.name,
                    descriptor: cand.symbol.descriptor,
                    owner_is_interface: cand.owner_is_interface,
                    is_static: cand.symbol.is_static(),
                    is_private: cand.symbol.is_private(),
                    varargs_elem_type: active_varargs_elem,
                    param_types: inst_params,
                    return_type: inst_ret.clone(),
                    erased_return_type: cand.symbol.return_type.erasure(),
                    decl_span: cand.symbol.span,
                }));
                return Some((res, inst_ret));
            }
        }

        // Fallback: check any unchecked poly arguments with `Type::Error` expected so they don't
        // emit redundant "lambda expression not expected here" cascades on overload failure.
        let mut final_arg_types: Vec<Type> = Vec::with_capacity(args.len());
        let mut poly_arg_had_error = false;
        for (i, arg_opt) in initial_arg_types.iter().enumerate() {
            if let Some(ty) = arg_opt {
                final_arg_types.push(ty.clone());
            } else if let Some(&arg_expr) = args.get(i) {
                let diag_before = self.diagnostics.error_count();
                final_arg_types.push(self.check_expr(arg_expr, Some(&Type::Error)));
                if self.diagnostics.error_count() > diag_before {
                    poly_arg_had_error = true;
                }
            }
        }
        // Suppress cascading overload diagnostics when an argument or explicit type argument
        // already failed type checking (only counting poly args that actually emitted an error,
        // since `check_expr(..., Some(&Type::Error))` returns `Type::Error` even for valid lambdas).
        if initial_arg_types
            .iter()
            .any(|o| o.as_ref().is_some_and(Type::contains_error))
            || poly_arg_had_error
            || explicit_targs.iter().any(Type::contains_error)
        {
            return None;
        }

        let is_ctor = candidates
            .first()
            .is_some_and(|c| c.symbol.is_constructor());
        let raw_name = candidates
            .first()
            .map_or("method", |c| c.symbol.name.as_str());
        let display_name = if is_ctor {
            candidates.first().map_or(raw_name, |c| {
                c.symbol.owner.rsplit(['/', '$']).next().unwrap_or(raw_name)
            })
        } else {
            raw_name
        };
        let arg_types_str = format_type_list(&final_arg_types);
        let sig_preview: Vec<String> = candidates
            .iter()
            .take(3)
            .map(|c| format!("`{}`", format_candidate_sig(c)))
            .collect();
        let help = if let [only] = sig_preview.as_slice() {
            format!("expected signature: {only}")
        } else if !sig_preview.is_empty() {
            let more = if candidates.len() > 3 { ", ..." } else { "" };
            format!("available overloads: {}{more}", sig_preview.join(", "))
        } else {
            "check the argument count and types against the declared signature".to_string()
        };
        let msg = if is_ctor {
            format!("no suitable constructor found for {display_name}({arg_types_str})")
        } else {
            format!("no suitable method found for {display_name}({arg_types_str})")
        };
        let mut diag =
            Diagnostic::error(DiagnosticCode::NO_SUITABLE_METHOD, span, msg).with_help(help);
        let mut cand_infos = Vec::new();
        let single_candidate = candidates.len() == 1;
        for cand in candidates.iter().take(4) {
            let (reason, offending_arg) =
                self.explain_overload_candidate(cand, explicit_targs, args, &final_arg_types);
            cand_infos.push(crate::diagnostic::OverloadCandidateInfo {
                signature: format_candidate_sig(cand),
                reason: reason.clone(),
                arg_index: None,
                expected_type: None,
                provided_type: None,
            });
            diag = diag.with_note(reason);
            if single_candidate {
                if let Some((arg_span, arg_msg)) = offending_arg
                    && !arg_span.file.is_synthetic()
                    && arg_span != span
                {
                    diag = diag.with_label(Label::secondary(arg_span, arg_msg));
                }
                if !cand.symbol.span.file.is_synthetic() && cand.symbol.span != span {
                    diag = diag.with_label(Label::secondary(
                        cand.symbol.span,
                        format!("`{}` declared here", format_candidate_sig(cand)),
                    ));
                }
            }
        }
        diag = diag.with_detail_info(crate::diagnostic::DiagnosticDetail::OverloadMismatch {
            name: display_name.to_string(),
            arg_types: final_arg_types.iter().map(ToString::to_string).collect(),
            candidates: cand_infos,
        });
        if candidates.len() > 4 {
            let rem = candidates.len() - 4;
            diag = diag.with_note(format!(
                "... and {rem} additional inapplicable {}",
                if rem == 1 { "candidate" } else { "candidates" }
            ));
        }
        self.diagnostics.push(diag);
        None
    }

    fn refine_poly_arg_formal(
        &self,
        cand: &CandidateMethod,
        arg_index: usize,
        expected: Option<&Type>,
    ) -> Option<Type> {
        let orig_fp = cand.subst_params.get(arg_index)?;
        let candidate_ty = if cand.symbol.type_params.is_empty() {
            orig_fp.clone()
        } else {
            let exp = expected?;
            let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                cand.symbol.type_params.iter().map(|tp| tp.name).collect();
            let mut tmp_ctx = InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
                (
                    tp.name,
                    tp.upper_bound().tag_type_vars_scoped(
                        &m_tp_names,
                        Some(METHOD_TYPE_VAR_TAG),
                        METHOD_TYPE_VAR_TAG,
                    ),
                )
            }))
            .with_owner_filter(METHOD_TYPE_VAR_TAG);
            tmp_ctx.constrain_return(self.table, &cand.subst_return, exp);
            tmp_ctx.incorporate_bounds(self.table);
            let mentioned_tps: smallvec::SmallVec<Symbol, 4> = cand
                .symbol
                .type_params
                .iter()
                .filter(|tp| type_mentions_var(orig_fp, tp.name))
                .map(|tp| tp.name)
                .collect();
            if !mentioned_tps.is_empty()
                && !mentioned_tps
                    .iter()
                    .any(|&name| tmp_ctx.is_constrained(name))
            {
                return None;
            }
            let unconstrained: AHashSet<Symbol> = cand
                .symbol
                .type_params
                .iter()
                .filter(|tp| !tmp_ctx.is_constrained(tp.name))
                .map(|tp| tp.name)
                .collect();
            let seed = tmp_ctx.resolve(self.table);
            if unconstrained.is_empty() {
                orig_fp.substitute_for_owner(&seed, METHOD_TYPE_VAR_TAG)
            } else {
                substitute_unconstrained_to_wildcards(orig_fp, &seed, &unconstrained)
            }
        };
        if cand
            .symbol
            .type_params
            .iter()
            .any(|tp| type_mentions_var(&candidate_ty, tp.name))
        {
            return None;
        }
        Some(candidate_ty)
    }

    fn infer_method_type_args_ext(
        &self,
        cand: &CandidateMethod,
        explicit_targs: &[Type],
        arg_types: &[Option<Type>],
        expected: Option<&Type>,
        is_varargs_phase: bool,
    ) -> (AHashMap<Symbol, Type>, AHashSet<Symbol>) {
        if cand.symbol.type_params.is_empty() {
            return (AHashMap::new(), AHashSet::new());
        }
        if !explicit_targs.is_empty() {
            let mut map = AHashMap::new();
            for (tp, arg) in cand.symbol.type_params.iter().zip(explicit_targs.iter()) {
                map.insert(tp.name, arg.clone());
            }
            return (map, AHashSet::new());
        }
        let m_tp_names: smallvec::SmallVec<Symbol, 4> =
            cand.symbol.type_params.iter().map(|tp| tp.name).collect();
        let mut ctx = InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
            (
                tp.name,
                tp.upper_bound().tag_type_vars_scoped(
                    &m_tp_names,
                    Some(METHOD_TYPE_VAR_TAG),
                    METHOD_TYPE_VAR_TAG,
                ),
            )
        }))
        .with_owner_filter(METHOD_TYPE_VAR_TAG);
        for (i, arg_opt) in arg_types.iter().enumerate() {
            let Some(actual) = arg_opt else {
                continue;
            };
            let formal = if is_varargs_phase && i + 1 >= cand.subst_params.len() {
                match cand.subst_params.last() {
                    Some(Type::Array(e)) => e.as_ref(),
                    Some(other) => other,
                    None => continue,
                }
            } else if let Some(fp) = cand.subst_params.get(i) {
                fp
            } else {
                continue;
            };
            ctx.constrain_subtype(self.table, actual, formal);
        }
        if let Some(exp) = expected {
            ctx.constrain_return(self.table, &cand.subst_return, exp);
        }
        ctx.incorporate_bounds(self.table);
        let unconstrained = cand
            .symbol
            .type_params
            .iter()
            .filter(|tp| ctx.is_open_var(tp.name))
            .map(|tp| tp.name)
            .collect();
        (ctx.resolve(self.table), unconstrained)
    }

    /// Disambiguate overloaded methods taking functional interfaces when a lambda argument is
    /// strictly void-compatible (`() -> voidCall()`) or strictly value-compatible (JLS §15.12.2.1 / §15.27.2).
    fn filter_matches_by_lambda_return_kind(
        &mut self,
        matches: &mut smallvec::SmallVec<MatchedCandidate<'_>, 2>,
        args: &[ExprId],
    ) {
        for (i, &arg) in args.iter().enumerate() {
            if matches.len() <= 1 {
                break;
            }
            let stripped = strip_parens(self.arena, arg);
            let ExprKind::Lambda(lam) = &self.arena.expr(stripped).kind else {
                continue;
            };
            let (params, body) = (&lam.params, &lam.body);
            let has_void_cand = matches.iter().any(|(_, ps, _, _)| {
                ps.get(i)
                    .and_then(|p| self.table.resolve_functional_interface(p))
                    .is_some_and(|ft| ft.sam_return_type == Type::Void)
            });
            let has_non_void_cand = matches.iter().any(|(_, ps, _, _)| {
                ps.get(i)
                    .and_then(|p| self.table.resolve_functional_interface(p))
                    .is_some_and(|ft| ft.sam_return_type != Type::Void)
            });
            if !has_void_cand || !has_non_void_cand {
                continue;
            }
            let (void_ok, value_ok, prefer_non_void) = match body {
                LambdaBody::Block(b) => {
                    let has_val = block_has_value_return(self.arena, b);
                    let has_void_ret = block_has_void_return(self.arena, b);
                    // JLS §15.27.2: a block lambda that cannot complete normally and has no
                    // `return;` (e.g. `() -> { throw new IOException(); }`) is BOTH void- and
                    // value-compatible.
                    let void_compat = !has_val;
                    let value_compat = !has_void_ret && (has_val || !self.end_reachable(b.stmts));
                    (void_compat, value_compat, false)
                }
                LambdaBody::Expr(e) => {
                    let is_stmt_expr = matches!(
                        self.arena.expr(*e).kind,
                        ExprKind::MethodCall(_)
                            | ExprKind::Assign { .. }
                            | ExprKind::NewClass(_)
                            | ExprKind::Unary {
                                op: UnaryOp::PreInc
                                    | UnaryOp::PreDec
                                    | UnaryOp::PostInc
                                    | UnaryOp::PostDec,
                                ..
                            }
                    );
                    if !is_stmt_expr {
                        (false, true, false)
                    } else if matches!(params, LambdaParams::Inferred(v) if v.is_empty())
                        || matches!(params, LambdaParams::Typed(v) if v.is_empty())
                    {
                        let saved_diags = self.diagnostics.items().len();
                        let ty = self.with_suppressed_suggestions(|this| this.check_expr(*e, None));
                        self.diagnostics.truncate(saved_diags);
                        if ty == Type::Void {
                            (true, false, false)
                        } else if !ty.is_error() {
                            // JLS §15.12.2.5: a 0-parameter lambda is explicitly typed; when its
                            // body produces a non-void value, a non-void SAM return type (`Callable`)
                            // is strictly more specific than a `void` SAM return type (`Runnable`).
                            (true, true, true)
                        } else {
                            (true, true, false)
                        }
                    } else {
                        (true, true, false)
                    }
                }
            };
            if void_ok != value_ok || prefer_non_void {
                let want_void = void_ok && !value_ok;
                let filtered: smallvec::SmallVec<_, 2> = matches
                    .iter()
                    .filter(|(_, ps, _, _)| {
                        ps.get(i)
                            .and_then(|p| self.table.resolve_functional_interface(p))
                            .is_some_and(|ft| (ft.sam_return_type == Type::Void) == want_void)
                    })
                    .cloned()
                    .collect();
                if !filtered.is_empty() {
                    *matches = filtered;
                }
            }
        }
    }

    /// Compare unrelated functional targets using the result expressions (JLS 15.12.2.5).
    fn functional_more_specific(&mut self, arg: ExprId, a: &Type, b: &Type) -> bool {
        let id = strip_parens(self.arena, arg);
        let expr = self.arena.expr(id);
        if !matches!(expr.kind, ExprKind::Lambda(_) | ExprKind::MethodRef(_))
            || is_subtype(self.table, b, a)
        {
            return false;
        }
        let (Some(left), Some(right)) = (
            self.table.resolve_functional_interface(a),
            self.table.resolve_functional_interface(b),
        ) else {
            return false;
        };
        if left.sam_param_types != right.sam_param_types || left.sam_return_type == Type::Void {
            return false;
        }
        let lhs = &left.sam_return_type;
        let rhs = &right.sam_return_type;
        let covariant = *rhs == Type::Void || is_subtype(self.table, lhs, rhs);
        let preferred_kind = |ty: &Type| {
            !ty.is_error()
                && *ty != Type::Void
                && lhs.is_primitive() != rhs.is_primitive()
                && lhs.is_primitive() == ty.is_primitive()
        };
        match &expr.kind {
            ExprKind::MethodRef(_) => self
                .exact_method_ref_signature(id, &left.sam_param_types)
                .and_then(|sig| sig.exact_result)
                .is_some_and(|ty| covariant || preferred_kind(&ty)),
            ExprKind::Lambda(lam) => {
                let (params, body) = (&lam.params, &lam.body);
                let explicit = match params {
                    LambdaParams::SingleInferred(_) => false,
                    LambdaParams::Inferred(ps) => ps.is_empty(),
                    LambdaParams::Typed(ps) => ps.iter().all(|p| !matches!(p.ty, TypeRef::Var(_))),
                };
                if !explicit || covariant || lhs.is_primitive() == rhs.is_primitive() {
                    return explicit && covariant;
                }
                // Attribute the body without converting its results to either candidate's
                // return type. The selected target is checked normally after selection.
                let pending = self.diagnostics.items().len();
                let saved = self.lambda_ret_override.replace(Type::object());
                let _ = self.with_suppressed_suggestions(|this| {
                    this.check_lambda(expr, params, body, Some(a))
                });
                self.lambda_ret_override = saved;
                self.diagnostics.truncate(pending);
                match body {
                    LambdaBody::Expr(e) => preferred_kind(self.sema.get_type(*e)),
                    LambdaBody::Block(block) => {
                        let mut returns = Vec::new();
                        self.collect_block_return_types(block, &mut returns);
                        !returns.is_empty() && returns.iter().all(|(_, ty)| preferred_kind(ty))
                    }
                }
            }
            _ => false,
        }
    }

    /// Extract parameter pairs for inference and the return type when the reference is exact
    /// (single candidate overload matching arity, JLS §18.2.1.3) when inferring unconstrained SAM
    /// parameter type variables (e.g. `packageAction(this::prepareConfigFiles)`).
    fn exact_method_ref_signature(
        &mut self,
        expr_id: ExprId,
        orig_sam_params: &[Type],
    ) -> Option<MethodRefSignature> {
        let ExprKind::MethodRef(mr) = &self.arena.expr(expr_id).kind else {
            return None;
        };
        let (receiver, name) = (&mr.receiver, &mr.name);
        if name.name == "new" {
            return None;
        }
        let saved_diags = self.diagnostics.items().len();
        let (recv_is_type, recv_ty, is_super) =
            self.with_suppressed_suggestions(|this| match receiver {
                MethodRefReceiver::Type(tr) => (true, this.resolve_local_or_type_ref(tr), false),
                MethodRefReceiver::Expr(e) => {
                    if let ExprKind::Ident(id) = &this.arena.expr(*e).kind
                        && this.lookup_local(&id.name).is_none()
                        && let Some(sym) = Symbol::lookup(&id.name)
                        && let Some(tv) = this.tv_scope.get(&sym).cloned()
                    {
                        (true, tv, false)
                    } else {
                        let t = this.check_expr_inner(*e, None, true);
                        let is_t =
                            matches!(this.sema.get_resolution(*e), Some(Resolution::Type(_)));
                        (is_t, t, false)
                    }
                }
                MethodRefReceiver::Super(_, _) => (false, Type::Error, true),
            });
        self.diagnostics.truncate(saved_diags);
        if is_super {
            return None;
        }
        let sam_arity = orig_sam_params.len();
        let candidates = reference_candidates(self.table, &recv_ty, &name.name);
        let mut matching: Vec<&CandidateMethod> = Vec::new();
        for cand in &candidates {
            if !cand.symbol.type_params.is_empty() || cand.symbol.is_varargs() {
                continue;
            }
            let expected_arity = if is_super {
                Some(sam_arity)
            } else if recv_is_type {
                if cand.symbol.is_static() {
                    Some(sam_arity)
                } else if sam_arity > 0 {
                    Some(sam_arity - 1)
                } else {
                    None
                }
            } else if !cand.symbol.is_static() {
                Some(sam_arity)
            } else {
                None
            };
            if expected_arity == Some(cand.subst_params.len()) {
                matching.push(cand);
            }
        }
        if matching.len() != 1 {
            return None;
        }
        let cand = *matching.first()?;
        let mut pairs: Vec<(Type, Type)> = Vec::new();
        let sam_slice = if recv_is_type && !cand.symbol.is_static() {
            let is_raw_generic = matches!(
                &recv_ty,
                Type::Class(ct)
                    if ct.is_raw
                        || (ct.args.is_empty()
                            && self
                                .table
                                .get_class(&ct.internal_name)
                                .is_some_and(|c| !c.type_params.is_empty()))
            );
            if !is_raw_generic && let Some(first_sam) = orig_sam_params.first() {
                pairs.push((recv_ty, first_sam.clone()));
            }
            orig_sam_params.get(1..)?
        } else {
            orig_sam_params
        };
        if cand.subst_params.len() != sam_slice.len() {
            return None;
        }
        pairs.extend(
            cand.subst_params
                .iter()
                .cloned()
                .zip(sam_slice.iter().cloned()),
        );
        let result = (candidates.len() == 1).then(|| cand.subst_return.clone());
        Some(MethodRefSignature {
            param_pairs: pairs,
            exact_result: result,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checks poly-expression compatibility for conditionals, switches, diamonds, lambdas, and method refs"
    )]
    fn is_poly_compatible(&mut self, expr_id: ExprId, formal: &Type, phase: u8) -> bool {
        match &self.arena.expr(expr_id).kind {
            ExprKind::Paren(inner) => self.is_poly_compatible(*inner, formal, phase),
            ExprKind::Conditional {
                then_expr,
                else_expr,
                ..
            } => {
                let then_id = *then_expr;
                let else_id = *else_expr;
                let mut check_branch = |b: ExprId| -> bool {
                    if is_poly_expr(self.arena, b) {
                        self.is_poly_compatible(b, formal, phase)
                    } else if formal.is_error()
                        || matches!(formal, Type::TypeVar(_))
                        || type_has_owner_var(formal, METHOD_TYPE_VAR_TAG)
                        || is_poly_invocation_arg(self.arena, b)
                    {
                        true
                    } else {
                        let saved_diags = self.diagnostics.items().len();
                        let saved_type = self.sema.get_type(b).clone();
                        let saved_res = self.sema.get_resolution(b).cloned();
                        let bt = self.with_suppressed_suggestions(|this| this.check_expr(b, None));
                        let ok = self.diagnostics.items().len() == saved_diags
                            && (bt.is_error() || is_assignable(self.table, formal, &bt));
                        self.diagnostics.truncate(saved_diags);
                        self.sema.set_type(b, saved_type);
                        if let Some(res) = saved_res {
                            self.sema.set_resolution(b, res);
                        }
                        ok
                    }
                };
                check_branch(then_id) && check_branch(else_id)
            }
            ExprKind::MethodCall(_) => true,
            ExprKind::Switch(_) => {
                if *formal == Type::Void {
                    return false;
                }
                if formal.is_error() || matches!(formal, Type::TypeVar(_)) {
                    return true;
                }
                let saved_diag_len = self.diagnostics.items().len();
                let saved_type = self.sema.get_type(expr_id).clone();
                let saved = self.invocation_switch.replace(phase);
                let ty =
                    self.with_suppressed_suggestions(|this| this.check_expr(expr_id, Some(formal)));
                self.invocation_switch = saved;
                let ok = self.diagnostics.items().len() == saved_diag_len
                    && is_assignable(self.table, formal, &ty);
                self.diagnostics.truncate(saved_diag_len);
                self.sema.set_type(expr_id, saved_type);
                ok
            }
            ExprKind::NewClass(nc) => {
                if formal.is_primitive() {
                    return false;
                }
                let saved_diags = self.diagnostics.items().len();
                let saved_uses = self.sema.type_uses.len();
                let saved_lint = self.lint_enabled;
                self.lint_enabled = false;
                self.suppress_suggestions += 1;
                let raw_ty = if let Some(q) = nc.qualifier {
                    let qt = self.check_expr(q, None);
                    if qt.is_error() {
                        Type::Error
                    } else if let TypeRef::Named { segments, .. } = &nc.ty
                        && !segments.is_empty()
                    {
                        let qual_cts = type_to_class_types_in_table(self.table, &qt);
                        let mut found = None;
                        for qct in &qual_cts {
                            let mut cur = qct.internal_name.to_string();
                            let mut ok = true;
                            for seg in segments {
                                if let Some(nested) =
                                    find_nested_type_in_hierarchy(self.table, &cur, &seg.name.name)
                                {
                                    cur = nested;
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                found = Some(Type::class(cur));
                                break;
                            }
                        }
                        found.unwrap_or(Type::Error)
                    } else {
                        Type::Error
                    }
                } else {
                    self.resolve_local_type(&nc.ty)
                };
                self.suppress_suggestions -= 1;
                self.lint_enabled = saved_lint;
                self.diagnostics.truncate(saved_diags);
                self.sema.type_uses.truncate(saved_uses);
                raw_ty.is_error()
                    || is_erased_subtype(
                        self.table,
                        raw_ty.internal_symbol(),
                        formal.internal_symbol(),
                    )
                    // A diamond expression still has to satisfy the erased upper
                    // bound of a candidate's inference variable (JLS 15.12.2).
                    || formal.is_error()
                    || formal.is_object()
            }
            ExprKind::Lambda(lam) => {
                let params = &lam.params;
                let body = &lam.body;
                let saved = self.diagnostics.items().len();
                let ground = self.with_suppressed_suggestions(|this| {
                    this.explicit_lambda_target(formal, params)
                });
                self.diagnostics.truncate(saved);
                let target_ref = ground.as_ref().unwrap_or(formal);
                let Some(ft) = self.table.resolve_functional_interface(target_ref) else {
                    return match formal {
                        Type::Error => true,
                        Type::TypeVar(tv) => {
                            tv.upper_bound.is_object()
                                || self
                                    .table
                                    .resolve_functional_interface(&tv.upper_bound)
                                    .is_some()
                        }
                        _ => false,
                    };
                };
                let arity = match params {
                    LambdaParams::SingleInferred(_) => 1,
                    LambdaParams::Inferred(v) => v.len(),
                    LambdaParams::Typed(v) => v.len(),
                };
                if arity != ft.sam_param_types.len() {
                    return false;
                }
                if let LambdaParams::Typed(ps) = params {
                    let saved_diags = self.diagnostics.items().len();
                    let saved_uses = self.sema.type_uses.len();
                    let mut all_match = true;
                    for (p, sam_ty) in ps.iter().zip(ft.sam_param_types.iter()) {
                        if matches!(p.ty, TypeRef::Var(_)) || sam_ty.is_error() {
                            continue;
                        }
                        let mut p_ty = self.with_suppressed_suggestions(|this| {
                            this.resolve_local_or_type_ref(&p.ty)
                        });
                        for _ in 0..p.extra_dims {
                            p_ty = Type::Array(Arc::new(p_ty));
                        }
                        if p.is_varargs {
                            p_ty = Type::Array(Arc::new(p_ty));
                        }
                        if p_ty.is_error() {
                            continue;
                        }
                        if type_has_owner_var(sam_ty, METHOD_TYPE_VAR_TAG) {
                            if !matches!(sam_ty, Type::TypeVar(_))
                                && p_ty.erasure() != sam_ty.erasure()
                            {
                                all_match = false;
                                break;
                            }
                        } else if p_ty != *sam_ty {
                            all_match = false;
                            break;
                        }
                    }
                    self.diagnostics.truncate(saved_diags);
                    self.sema.type_uses.truncate(saved_uses);
                    if !all_match {
                        return false;
                    }
                }
                // Check void-compatibility vs value-compatibility shape (JLS §15.12.2.1 / §15.27.2).
                match body {
                    LambdaBody::Expr(e) => {
                        if ft.sam_return_type == Type::Void
                            && !is_statement_expression(&self.arena.expr(*e).kind)
                        {
                            return false;
                        }
                    }
                    LambdaBody::Block(b) => {
                        let has_val = block_has_value_return(self.arena, b);
                        let has_void_ret = block_has_void_return(self.arena, b);
                        if ft.sam_return_type == Type::Void {
                            if has_val {
                                return false;
                            }
                        } else if has_void_ret || (!has_val && self.end_reachable(b.stmts)) {
                            return false;
                        }
                    }
                }
                // JLS §15.12.2.1: explicitly typed lambdas are pertinent to applicability; check
                // return/body compatibility when the SAM parameter and return types are concrete.
                let is_explicit = match params {
                    LambdaParams::SingleInferred(_) => false,
                    LambdaParams::Inferred(v) => v.is_empty(),
                    LambdaParams::Typed(ps) => ps.iter().all(|p| !matches!(p.ty, TypeRef::Var(_))),
                };
                let ret_has_open_var = type_has_owner_var(&ft.sam_return_type, METHOD_TYPE_VAR_TAG);
                if is_explicit
                    && ft.sam_return_type != Type::Void
                    && !ft.sam_return_type.is_error()
                    && !ft
                        .sam_param_types
                        .iter()
                        .any(|p| type_has_owner_var(p, METHOD_TYPE_VAR_TAG))
                {
                    let expr = self.arena.expr(expr_id);
                    let saved_diags = self.diagnostics.items().len();
                    let saved_uses = self.sema.type_uses.len();
                    let saved_lint = self.lint_enabled;
                    let saved_target = self.sema.lambda_targets.get(&expr_id).cloned();
                    self.lint_enabled = false;
                    let _ = self.with_suppressed_suggestions(|this| {
                        this.check_lambda(expr, params, body, Some(target_ref))
                    });
                    let had_diags = self.diagnostics.items().len() > saved_diags;
                    self.lint_enabled = saved_lint;
                    self.diagnostics.truncate(saved_diags);
                    self.sema.type_uses.truncate(saved_uses);
                    if let Some(prev) = saved_target {
                        self.sema.lambda_targets.insert(expr_id, prev);
                    } else {
                        self.sema.lambda_targets.remove(&expr_id);
                    }
                    match body {
                        LambdaBody::Expr(e) => {
                            let actual = self.sema.get_type(*e).clone();
                            if actual == Type::Void {
                                return false;
                            }
                            if !ret_has_open_var
                                && !actual.is_error()
                                && !self.is_assignable_with_const(&ft.sam_return_type, &actual, *e)
                            {
                                return false;
                            }
                            if !ret_has_open_var
                                && had_diags
                                && matches!(
                                    self.arena.expr(strip_parens(self.arena, *e)).kind,
                                    ExprKind::Lambda(_)
                                        | ExprKind::MethodRef(_)
                                        | ExprKind::Switch(_)
                                        | ExprKind::Conditional { .. }
                                )
                            {
                                return false;
                            }
                        }
                        LambdaBody::Block(b) => {
                            let mut returns = Vec::new();
                            self.collect_block_return_types(b, &mut returns);
                            for (ret_expr, ret_ty) in returns {
                                if ret_ty == Type::Void {
                                    return false;
                                }
                                if !ret_has_open_var
                                    && !ret_ty.is_error()
                                    && !self.is_assignable_with_const(
                                        &ft.sam_return_type,
                                        &ret_ty,
                                        ret_expr,
                                    )
                                {
                                    return false;
                                }
                            }
                        }
                    }
                }
                true
            }
            ExprKind::MethodRef(mr) => {
                let (receiver, name) = (&mr.receiver, &mr.name);
                let Some(ft) = self.table.resolve_functional_interface(formal) else {
                    return match formal {
                        Type::Error => true,
                        Type::TypeVar(tv) => {
                            tv.upper_bound.is_object()
                                || self
                                    .table
                                    .resolve_functional_interface(&tv.upper_bound)
                                    .is_some()
                        }
                        _ => false,
                    };
                };
                // Check method-reference arity against `ft.sam_param_types.len()` so overloaded methods
                // taking different-arity functional interfaces (e.g. `Comparator.thenComparing(Comparator)`
                // [arity 2] vs `thenComparing(Function)` [arity 1]) disambiguate cleanly!
                let sam_arity = ft.sam_param_types.len();
                let saved_diags = self.diagnostics.items().len();
                let saved_uses = self.sema.type_uses.len();
                let Some((recv_is_type, recv_ty)) =
                    self.with_suppressed_suggestions(|this| match receiver {
                        MethodRefReceiver::Type(tr) => {
                            Some((true, this.resolve_local_or_type_ref(tr)))
                        }
                        MethodRefReceiver::Expr(e) => {
                            if let ExprKind::Ident(id) = &this.arena.expr(*e).kind
                                && this.lookup_local(&id.name).is_none()
                                && let Some(sym) = Symbol::lookup(&id.name)
                                && let Some(tv) = this.tv_scope.get(&sym).cloned()
                            {
                                Some((true, tv))
                            } else {
                                let t = this.check_expr_inner(*e, None, true);
                                let is_t = matches!(
                                    this.sema.get_resolution(*e),
                                    Some(Resolution::Type(_))
                                );
                                Some((is_t, t))
                            }
                        }
                        MethodRefReceiver::Super(_, _) => None,
                    })
                else {
                    self.diagnostics.truncate(saved_diags);
                    self.sema.type_uses.truncate(saved_uses);
                    return true;
                };
                self.diagnostics.truncate(saved_diags);
                self.sema.type_uses.truncate(saved_uses);
                if name.name == "new" && matches!(recv_ty, Type::Array(_)) {
                    return sam_arity == 1;
                }
                let Some(owner_ct) = type_to_class_type_in_table(self.table, &recv_ty) else {
                    return true;
                };
                let lookup_name = if name.name == "new" {
                    "<init>"
                } else {
                    name.name.as_str()
                };
                let cands = reference_candidates(self.table, &recv_ty, lookup_name);
                if cands.is_empty() {
                    return true;
                }
                // JLS §15.12.2.1: an exact method reference (single non-varargs, non-generic
                // candidate on a non-raw class) is pertinent to applicability, so check receiver,
                // parameter, and return compatibility against `ft` using per-slot open-var guards.
                let is_raw_generic_owner = owner_ct.args.is_empty()
                    && self
                        .table
                        .get_class_sym(owner_ct.internal_name)
                        .is_some_and(|c| !c.type_params.is_empty());
                if cands.len() == 1
                    && let Some(c) = cands.first()
                    && !c.symbol.is_varargs()
                    && c.symbol.type_params.is_empty()
                    && !is_raw_generic_owner
                {
                    let (actual_params, unbound_ok) =
                        if name.name == "new" || !recv_is_type || c.symbol.is_static() {
                            (ft.sam_param_types.as_slice(), true)
                        } else if let Some((p0, rest)) = ft.sam_param_types.split_first() {
                            let recv_ok =
                                if type_has_owner_var(p0, METHOD_TYPE_VAR_TAG) || p0.is_error() {
                                    true
                                } else {
                                    let raw_owner = Type::Class(ClassType {
                                        internal_name: owner_ct.internal_name,
                                        args: crate::types::TypeArgs::default(),
                                        is_raw: true,
                                        owner: None,
                                    });
                                    p0.is_reference() && is_subtype(self.table, p0, &raw_owner)
                                };
                            (rest, recv_ok)
                        } else {
                            return false;
                        };
                    if !unbound_ok || actual_params.len() != c.subst_params.len() {
                        return false;
                    }
                    for (actual, formal_p) in actual_params.iter().zip(c.subst_params.iter()) {
                        if !actual.is_error()
                            && !formal_p.is_error()
                            && !type_has_owner_var(actual, METHOD_TYPE_VAR_TAG)
                            && !is_assignable(self.table, formal_p, actual)
                        {
                            return false;
                        }
                    }
                    let c_ret = if name.name == "new" {
                        recv_ty
                    } else {
                        c.subst_return.clone()
                    };
                    if ft.sam_return_type != Type::Void
                        && !ft.sam_return_type.is_error()
                        && !type_has_owner_var(&ft.sam_return_type, METHOD_TYPE_VAR_TAG)
                    {
                        if c_ret == Type::Void {
                            return false;
                        }
                        if !c_ret.is_error()
                            && !is_assignable(self.table, &ft.sam_return_type, &c_ret)
                        {
                            return false;
                        }
                    }
                    return true;
                }
                cands.iter().any(|c| {
                    let needed = if name.name == "new" || !recv_is_type || c.symbol.is_static() {
                        sam_arity
                    } else if sam_arity > 0 {
                        sam_arity - 1
                    } else {
                        return false;
                    };
                    if c.symbol.is_varargs() {
                        needed + 1 >= c.subst_params.len()
                    } else {
                        needed == c.subst_params.len()
                    }
                })
            }
            _ => {
                self.table.resolve_functional_interface(formal).is_some()
                    || matches!(formal, Type::TypeVar(_) | Type::Error)
                    || formal.is_object()
            }
        }
    }

    fn infer_lambda_body_return_type(&self, expr_id: ExprId) -> Option<Type> {
        if let ExprKind::Lambda(lam) = &self.arena.expr(expr_id).kind {
            match &lam.body {
                LambdaBody::Expr(e) => {
                    // A nested lambda/method-ref expression body has whatever dummy pre-poly target
                    // type was passed in — do not let that poison the outer inference variable!
                    if matches!(
                        self.arena.expr(strip_parens(self.arena, *e)).kind,
                        ExprKind::Lambda(_) | ExprKind::MethodRef(_)
                    ) {
                        return None;
                    }
                    let t = self.sema.get_type(*e).clone();
                    (!t.is_error() && !matches!(t, Type::Void | Type::Null)).then_some(t)
                }
                LambdaBody::Block(block) => {
                    let mut returns: Vec<(ExprId, Type)> = Vec::new();
                    self.collect_block_return_types(block, &mut returns);
                    // Filter out poly unconstrained return expressions (e.g. `Optional.empty()`,
                    // `MinimalFuture.failedFuture(ioe)`) whenever concrete return expressions exist!
                    let has_concrete = returns.iter().any(|(id, ty)| {
                        !ty.is_error()
                            && !matches!(ty, Type::Void | Type::Null)
                            && !self.poly_inferred_exprs.contains(id)
                    });
                    let mut acc: Option<Type> = None;
                    for (id, ty) in returns {
                        if ty.is_error() || matches!(ty, Type::Void | Type::Null) {
                            continue;
                        }
                        if has_concrete && self.poly_inferred_exprs.contains(&id) {
                            continue;
                        }
                        // Each return constrains the reference type variable independently.
                        let ty = ty.boxed();
                        acc = Some(match acc {
                            None => ty,
                            Some(prev) => lub(self.table, &prev, &ty),
                        });
                    }
                    acc
                }
            }
        } else {
            None
        }
    }

    fn collect_block_return_types(&self, block: &Block, out: &mut Vec<(ExprId, Type)>) {
        for &stmt in self.arena.stmt_list(block.stmts) {
            self.collect_stmt_return_types(stmt, out);
        }
    }

    fn collect_stmt_return_types(&self, stmt_id: StmtId, out: &mut Vec<(ExprId, Type)>) {
        match self.arena.stmt(stmt_id) {
            Stmt::Return { value: Some(e), .. } => {
                out.push((strip_parens(self.arena, *e), self.sema.get_type(*e).clone()));
            }
            Stmt::Block(b) => {
                self.collect_block_return_types(b, out);
            }
            Stmt::Synchronized(s) => {
                self.collect_block_return_types(&s.body, out);
            }
            Stmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_stmt_return_types(*then_branch, out);
                if let Some(eb) = *else_branch {
                    self.collect_stmt_return_types(eb, out);
                }
            }
            Stmt::While { body, .. }
            | Stmt::DoWhile { body, .. }
            | Stmt::Labeled { stmt: body, .. } => {
                self.collect_stmt_return_types(*body, out);
            }
            Stmt::For(f) => {
                self.collect_stmt_return_types(f.body, out);
            }
            Stmt::EnhancedFor(ef) => {
                self.collect_stmt_return_types(ef.body, out);
            }
            Stmt::Try(t) => {
                self.collect_block_return_types(&t.body, out);
                for c in &t.catches {
                    self.collect_block_return_types(&c.body, out);
                }
                if let Some(f) = &t.finally {
                    self.collect_block_return_types(f, out);
                }
            }
            Stmt::Switch(sw) => {
                for arm in &sw.arms {
                    match &arm.body {
                        SwitchArmBody::Block(b) => self.collect_block_return_types(b, out),
                        SwitchArmBody::Stmts(ss) => {
                            for &s in self.arena.stmt_list(*ss) {
                                self.collect_stmt_return_types(s, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            // Never descend into nested local type declarations!
            _ => {}
        }
    }

    fn collect_lambda_thrown_checked(&self, expr_id: ExprId) -> Vec<Type> {
        let ExprKind::Lambda(lam) = &self.arena.expr(expr_id).kind else {
            return Vec::new();
        };
        super::flow::lambda_thrown_types(
            &self.current_class,
            self.arena,
            &self.sema,
            self.table,
            self.lint,
            &lam.body,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "Handles qualified inner allocation, diamond inference, anonymous subclasses, and constructor resolution"
    )]
    fn check_new_class(
        &mut self,
        expr: &Expr,
        qualifier: Option<ExprId>,
        ctor_targs: &[TypeRef],
        ty_ref: &TypeRef,
        args: &[ExprId],
        anon_body: Option<&[MemberDecl]>,
        expected: Option<&Type>,
    ) -> Type {
        let qual_ty = qualifier.map(|q| self.check_expr(q, None));
        let is_diamond = matches!(
            ty_ref,
            TypeRef::Named { segments, .. }
                if segments.last().is_some_and(|s| s.type_args.as_ref().is_some_and(Vec::is_empty))
        );
        // JLS §15.9.1: Qualified `outer.new Inner(...)` resolves `Inner` as a member type of `outer`'s class!
        let mut target_ty = if let Some(qt) = qual_ty.as_ref() {
            if qt.is_error() {
                Type::Error
            } else if !qt.is_reference() || matches!(qt, Type::Null | Type::Array(_)) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        qualifier.map_or(expr.span, |q| self.arena.expr_span(q)),
                        format!("unexpected type: required class, found {qt}"),
                    )
                    .with_help(
                        "qualified `new` requires an enclosing class instance as the qualifier",
                    ),
                );
                Type::Error
            } else if let TypeRef::Named { segments, .. } = ty_ref
                && !segments.is_empty()
            {
                self.check_type_annotations(ty_ref);
                let qual_cts = type_to_class_types_in_table(self.table, qt);
                let mut resolved_internal: Option<(ClassType, String)> = None;
                for qct in &qual_cts {
                    let mut cur_internal = qct.internal_name.to_string();
                    let mut ok = true;
                    for seg in segments {
                        if let Some(nested) =
                            find_nested_type_in_hierarchy(self.table, &cur_internal, &seg.name.name)
                        {
                            cur_internal = nested;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        resolved_internal = Some((qct.clone(), cur_internal));
                        break;
                    }
                }
                if let Some((qt_ct, cur_internal)) = resolved_internal {
                    let mut vis_cur = qt_ct.internal_name.to_string();
                    for seg in segments {
                        if let Some(nested) =
                            find_nested_type_in_hierarchy(self.table, &vis_cur, &seg.name.name)
                        {
                            if !self
                                .table
                                .visible_type(self.file_id, &nested, &self.current_class)
                            {
                                self.diagnostics
                                    .push(self.table.type_invisibility_diagnostic(
                                        self.file_id,
                                        &nested,
                                        &seg.name.name,
                                        seg.name.span,
                                    ));
                            }
                            vis_cur = nested;
                        }
                    }
                    let mut ct = ClassType::simple(cur_internal.clone());
                    let owner_ct = self
                        .table
                        .get_class(&cur_internal)
                        .and_then(|c| c.enclosing_class)
                        .and_then(|enc| project_supertype(self.table, &qt_ct, enc))
                        .unwrap_or(qt_ct);
                    if !owner_ct.args.is_empty() || owner_ct.owner.is_some() {
                        ct = ct.with_owner(owner_ct);
                    }
                    if let Some(targs) = segments.last().and_then(|s| s.type_args.as_ref()) {
                        let (args, spans, had_prim) = self.resolve_targs(targs);
                        if !had_prim {
                            crate::sema::enter::validate_class_type_args(
                                self.table,
                                ct.internal_name,
                                None,
                                ct.owner.as_deref(),
                                targs.len(),
                                &args,
                                &spans,
                                ty_ref.span(),
                                self.diagnostics,
                            );
                        }
                        ct.args = args.into();
                    }
                    Type::Class(ct)
                } else {
                    let missing = segments
                        .iter()
                        .map(|s| s.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::UNRESOLVED,
                            ty_ref.span(),
                            "cannot find symbol",
                        )
                        .with_detail(format!("symbol:   class {missing}"))
                        .with_detail(format!("location: type {qt}"))
                        .with_help(format!("`{missing}` is not a member class of `{qt}`")),
                    );
                    Type::Error
                }
            } else {
                Type::Error
            }
        } else {
            self.resolve_local_or_type_ref(ty_ref)
        };
        if target_ty.is_error() {
            for &a in args {
                let _ = self.check_expr(a, Some(&Type::Error));
            }
            return Type::Error;
        }
        if !is_diamond {
            self.check_raw_type_warning(ty_ref, &target_ty);
        }
        let Type::Class(mut ct) = target_ty.clone() else {
            // Preserve parser diagnostics for incomplete array creation such as `new int`.
            if matches!(target_ty, Type::TypeVar(_)) {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    ty_ref.span(),
                    format!("unexpected type: required class, found {target_ty}"),
                ));
            }
            return Type::Error;
        };

        if let Some(cls) = self.table.get_class_sym(ct.internal_name) {
            if cls.kind == ClassKind::Enum {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "enum types may not be instantiated",
                ));
            } else if qualifier.is_some() && !cls.needs_outer_this() {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "qualified new of static class",
                ));
            } else if qualifier.is_none()
                && let Some(owner) = self.sema.constructor_outer(&cls)
                && !self.has_enclosing_instance(owner)
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    expr.span,
                    format!(
                        "an enclosing instance that contains {} is required",
                        cls.internal_name.replace(['/', '$'], ".")
                    ),
                ));
            }
        }
        // Check abstract/interface instantiation (allowed only with anonymous body!).
        if anon_body.is_none()
            && let Some(cls) = self.table.get_class(&ct.internal_name)
            && (cls.is_abstract() || cls.is_interface())
        {
            let mut diag = Diagnostic::error(
                DiagnosticCode::TYPE_MISMATCH,
                expr.span,
                format!("{} is abstract; cannot be instantiated", cls.simple_name),
            )
            .with_help(format!(
                "instantiate a concrete subclass of `{}` or provide an anonymous class body `{{ ... }}`",
                cls.simple_name
            ));
            if !cls.name_span.file.is_synthetic() && cls.name_span != expr.span {
                diag = diag.with_label(Label::secondary(
                    cls.name_span,
                    if cls.is_interface() {
                        "interface declared here"
                    } else {
                        "abstract class declared here"
                    },
                ));
            }
            self.diagnostics.push(diag);
        }

        let resolved_ctor_targs = self.resolve_invocation_type_args(ctor_targs);

        // JLS §15.9.3: Diamond `new Foo<>(args)` inference unified with generic overload resolution
        // and sequential poly-argument inference (`new CollectorImpl<>(() -> new int[1], (a, t) -> ...)`).
        let has_anon_body = anon_body.is_some();
        if is_diamond && !ctor_targs.is_empty() {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "cannot use '<>' with explicit type arguments for constructor",
                )
                .with_help(
                    "specify explicit class type arguments instead of `<>`, or remove the explicit constructor type arguments",
                ),
            );
        }
        if is_diamond
            && let Some(cls) = self.table.get_class(&ct.internal_name)
            && !cls.type_params.is_empty()
            && (!cls.is_interface() || has_anon_body)
        {
            let mut self_ty = default_class_type(&cls);
            if let Type::Class(ref mut inner) = self_ty {
                inner.owner.clone_from(&ct.owner);
            }
            let mut diamond_cands: Vec<CandidateMethod> = Vec::new();
            if cls.is_interface() {
                let tp_names: smallvec::SmallVec<Symbol, 4> =
                    cls.type_params.iter().map(|tp| tp.name).collect();
                // Anonymous interface diamond uses a synthetic constructor.
                // Its bounds must refer to the same inference variables as its return type.
                let mut type_params = cls.type_params.clone();
                for bound in type_params.iter_mut().flat_map(|tp| &mut tp.bounds) {
                    *bound = bound.tag_type_vars_scoped(
                        &tp_names,
                        Some(cls.internal_name),
                        METHOD_TYPE_VAR_TAG,
                    );
                }
                let sym = crate::sema::env::MethodSymbol {
                    owner: Symbol::OBJECT,
                    name: Symbol::INIT,
                    type_params,
                    params: Vec::new(),
                    param_names: Vec::new(),
                    return_type: Type::Void,
                    throws: Vec::new(),
                    access_flags: 0x0001,
                    descriptor: Symbol::intern("()V"),
                    has_default_value: false,
                    override_span: None,
                    deprecated: false,
                    safe_varargs: false,
                    is_polymorphic_signature: false,
                    span: Span::SYNTHETIC,
                };
                let subst_return = if let Type::Class(inner) = &self_ty {
                    let base = Type::Class(ClassType {
                        internal_name: inner.internal_name,
                        args: inner.args.clone(),
                        is_raw: inner.is_raw,
                        owner: None,
                    });
                    if let Type::Class(mut tagged) = base.tag_type_vars_scoped(
                        &tp_names,
                        Some(cls.internal_name),
                        METHOD_TYPE_VAR_TAG,
                    ) {
                        tagged.owner.clone_from(&inner.owner);
                        Type::Class(tagged)
                    } else {
                        self_ty.clone()
                    }
                } else {
                    self_ty.tag_type_vars_scoped(
                        &tp_names,
                        Some(cls.internal_name),
                        METHOD_TYPE_VAR_TAG,
                    )
                };
                diamond_cands.push(CandidateMethod {
                    symbol: sym,
                    owner_is_interface: false,
                    subst_params: Vec::new(),
                    subst_return,
                    subst_throws: Vec::new(),
                });
            } else {
                for m in &cls.methods {
                    if !m.is_constructor()
                        || m.is_bridge_or_synthetic()
                        || !self.is_member_accessible_for_owner(
                            &m.owner,
                            m.access_flags,
                            has_anon_body,
                            false,
                            m.owner,
                        )
                    {
                        continue;
                    }
                    diamond_cands.push(diamond_constructor(self.table, &cls, &self_ty, m));
                }
            }
            if !diamond_cands.is_empty() {
                let saved_diags = self.diagnostics.items().len();
                let mut resolved = self.resolve_call_from_candidates(
                    &diamond_cands,
                    &resolved_ctor_targs,
                    args,
                    expected,
                    expr.span,
                );
                // Only retry diamond inference without `expected` inside an explicit cast context
                // (e.g. `(List<E>) new List12<>(obj0, obj1)`), never swallowing assignment/return conflicts.
                let in_cast = self
                    .cast_target
                    .as_ref()
                    .is_some_and(|(e, _, _)| *e == expr.id);
                if resolved.is_none() && expected.is_some() && in_cast {
                    self.diagnostics.truncate(saved_diags);
                    resolved = self.resolve_call_from_candidates(
                        &diamond_cands,
                        &resolved_ctor_targs,
                        args,
                        None,
                        expr.span,
                    );
                }
                if let Some((res, inferred_ty)) = resolved {
                    let throws = std::mem::take(&mut self.last_call_throws);
                    if !throws.is_empty() {
                        self.sema.call_throws.insert(expr.id, throws);
                    }
                    self.sema.set_resolution(expr.id, res);
                    if let Type::Class(inferred_ct) = inferred_ty {
                        ct = inferred_ct;
                        ct.is_raw = false;
                        target_ty = Type::Class(ct.clone());
                    }
                    if has_anon_body && type_is_non_denotable(&target_ty) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                expr.span,
                                format!(
                                    "cannot infer type arguments for {}: inferred type {target_ty} is non-denotable",
                                    cls.simple_name
                                ),
                            )
                            .with_help(
                                "specify explicit denotable type arguments instead of `<>` on this anonymous class",
                            ),
                        );
                    }
                    // Anonymous class body checking (if any)
                    if let Some(body) = anon_body {
                        let anon_idx = self.next_anon_index(&self.current_class.clone());
                        let anon_name = self
                            .table
                            .anon_class_names
                            .get(&(self.file_id, expr.id))
                            .map_or_else(
                                || format!("{}${anon_idx}", self.current_class),
                                |s| s.as_str().to_string(),
                            );
                        self.sema
                            .anonymous_classes
                            .insert(expr.id, anon_name.clone());
                        self.anon_diamond_supers
                            .insert(anon_name.clone(), target_ty.clone());
                        self.check_class_members_inner(&anon_name, body, true);
                        self.anon_diamond_supers.remove(&anon_name);
                        return Type::Intersection(Arc::from([target_ty, Type::class(anon_name)]));
                    }
                    return target_ty;
                }
                return Type::Error;
            }
        }

        // Resolve constructor (for anonymous interface subclass, superclass constructor is `Object.<init>()`)
        let ctor_owner = if anon_body.is_some()
            && self
                .table
                .get_class(&ct.internal_name)
                .is_some_and(|c| c.is_interface())
        {
            ClassType::simple("java/lang/Object")
        } else {
            ct
        };

        if let Some((res, _)) = self.resolve_call_ext(
            &ctor_owner,
            "<init>",
            &resolved_ctor_targs,
            args,
            None,
            expr.span,
            true,
            has_anon_body,
        ) {
            let throws = std::mem::take(&mut self.last_call_throws);
            if !throws.is_empty() {
                self.sema.call_throws.insert(expr.id, throws);
            }
            self.sema.set_resolution(expr.id, res);
        }

        if let Some(body) = anon_body {
            let anon_name = self
                .table
                .anon_class_names
                .get(&(self.file_id, expr.id))
                .map_or_else(
                    || {
                        let idx = self.next_anon_index(&self.current_class.clone());
                        format!("{}${idx}", self.current_class)
                    },
                    |s| s.as_str().to_string(),
                );
            self.sema
                .anonymous_classes
                .insert(expr.id, anon_name.clone());
            if qualifier.is_some() {
                let target_internal = target_ty.internal_name();
                let is_iface = self
                    .table
                    .get_class(&target_internal)
                    .is_some_and(|c| c.is_interface());
                let (sc, ifs) = if is_iface {
                    ("java/lang/Object".to_string(), vec![target_internal])
                } else {
                    (target_internal, Vec::new())
                };
                self.sema
                    .anon_super_overrides
                    .insert(anon_name.clone(), (sc, ifs));
                self.anon_diamond_supers
                    .insert(anon_name.clone(), target_ty.clone());
            }
            self.check_class_members_inner(&anon_name, body, true);
            if qualifier.is_some() {
                self.anon_diamond_supers.remove(&anon_name);
                return Type::Intersection(Arc::from([target_ty, Type::class(anon_name)]));
            }
            // JLS §15.9.5 / §14.4.1: anonymous class creation has the anonymous class's own type
            // so `var anon = new Object() { int extra = 42; }; anon.extra` resolves!
            if self.table.get_class(&anon_name).is_some() {
                return Type::Class(ClassType::simple(anon_name));
            }
        }

        target_ty
    }

    // JLS 18.5.3: explicit lambda parameter types constrain the wildcard
    // arguments by equality before deriving the function descriptor.
    fn explicit_lambda_target(&mut self, target: &Type, params: &LambdaParams) -> Option<Type> {
        let LambdaParams::Typed(ps) = params else {
            return None;
        };
        if ps.iter().any(|p| matches!(p.ty, TypeRef::Var(_))) {
            return None;
        }
        if let Type::Intersection(parts) = target {
            let mut changed = false;
            let updated: Vec<Type> = parts
                .iter()
                .map(|part| {
                    if let Some(grounded) = self.explicit_lambda_target(part, params) {
                        changed = true;
                        grounded
                    } else {
                        part.clone()
                    }
                })
                .collect();
            return changed.then(|| Type::Intersection(Arc::from(updated)));
        }
        let Type::Class(ct) = target else {
            return None;
        };
        if !ct
            .args
            .iter()
            .any(|arg| matches!(arg, TypeArg::Wildcard { .. }))
        {
            return None;
        }
        let cls = self.table.get_class_sym(ct.internal_name)?;
        let template = self
            .table
            .resolve_functional_interface(&default_class_type(&cls))?;
        let mut ctx = InferenceContext::new(
            cls.type_params
                .iter()
                .zip(ct.args.iter())
                .filter(|(_, arg)| matches!(arg, TypeArg::Wildcard { .. }))
                .map(|(tp, _)| (tp.name, tp.upper_bound())),
        )
        .with_owner_filter(ct.internal_name);
        let saved_diags = self.diagnostics.items().len();
        let saved_uses = self.sema.type_uses.len();
        self.with_suppressed_suggestions(|this| {
            for (p, formal) in ps.iter().zip(&template.sam_param_types) {
                let mut ty = this.resolve_local_or_type_ref(&p.ty);
                for _ in 0..usize::from(p.extra_dims) + usize::from(p.is_varargs) {
                    ty = Type::Array(Arc::new(ty));
                }
                ctx.constrain_eq(this.table, &ty, formal);
            }
        });
        self.diagnostics.truncate(saved_diags);
        self.sema.type_uses.truncate(saved_uses);
        let solved = ctx.resolve(self.table);
        if ctx.has_conflicting_bounds(self.table, &solved) {
            return None;
        }
        let mut ground = ct.clone();
        ground.args = cls
            .type_params
            .iter()
            .zip(ct.args.iter())
            .map(|(tp, arg)| {
                if ctx.is_constrained(tp.name)
                    && let Some(ty) = solved.get(&tp.name)
                {
                    TypeArg::Exact(ty.clone())
                } else {
                    arg.clone()
                }
            })
            .collect();
        let subst = crate::types::hierarchy::build_type_param_subst(self.table, &ground);
        for (tp, arg) in cls.type_params.iter().zip(ground.args.iter()) {
            if let TypeArg::Exact(t) = arg
                && ctx.is_constrained(tp.name)
                && !is_subtype(self.table, t, &tp.upper_bound().substitute(&subst))
            {
                return None;
            }
        }
        let ground = Type::Class(ground);
        is_subtype(self.table, &ground, target).then_some(ground)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Validates lambda target type, parameter types, and expression/block body"
    )]
    fn check_lambda(
        &mut self,
        expr: &Expr,
        params: &LambdaParams,
        body: &LambdaBody,
        expected: Option<&Type>,
    ) -> Type {
        let Some(exp) = expected else {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "lambda expression not expected here",
                )
                .with_help(
                    "lambdas require a functional interface target type (e.g., assign to a typed variable or cast to a functional interface)",
                ),
            );
            return Type::Error;
        };
        if exp.is_error() {
            return Type::Error;
        }
        let target_ty = self
            .explicit_lambda_target(exp, params)
            .unwrap_or_else(|| exp.clone());
        let Some(mut ft) = self.table.resolve_functional_interface(&target_ty) else {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    format!("incompatible types: {target_ty} is not a functional interface"),
                )
                .with_help(format!(
                    "a lambda target must be an interface with exactly one abstract method; `{target_ty}` is not one"
                )),
            );
            return Type::Error;
        };
        if ft.sam_is_generic {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    format!("incompatible types: {target_ty} is not a functional interface"),
                )
                .with_detail(format!("target method {} is generic", ft.sam_name))
                .with_help(
                    "lambdas cannot implement generic functional interface methods; use a method reference or anonymous class instead",
                ),
            );
            return Type::Error;
        }
        let lambda_arity = match params {
            LambdaParams::SingleInferred(_) => 1,
            LambdaParams::Inferred(ids) => ids.len(),
            LambdaParams::Typed(ps) => ps.len(),
        };
        if lambda_arity != ft.sam_param_types.len() {
            let expected_arity = ft.sam_param_types.len();
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "incompatible types: incompatible parameter types in lambda expression",
                )
                .with_help(format!(
                    "expected {expected_arity} parameter(s) for `{target_ty}`, but found {lambda_arity}"
                )),
            );
        }
        let inferring_return = self.lambda_ret_override.is_some();
        let body_sam_ret = self
            .lambda_ret_override
            .take()
            .unwrap_or_else(|| ft.sam_return_type.clone());
        ft.sam_return_type = body_sam_ret.clone();

        self.sema.lambda_targets.insert(expr.id, ft.clone());
        let saved_return = std::mem::replace(&mut self.return_type, body_sam_ret.clone());
        let saved_member_ctx = std::mem::replace(&mut self.member_context, MemberContext::Method);
        let saved_control = std::mem::take(&mut self.control_frames);
        let saved_switches = std::mem::take(&mut self.switch_contexts);
        let saved_inv_switch = self.invocation_switch.take();
        self.push_scope();
        self.declare_lambda_params(params, &ft.sam_param_types);
        match body {
            LambdaBody::Expr(e) => {
                if body_sam_ret == Type::Void {
                    if is_statement_expression(&self.arena.expr(*e).kind) {
                        let _ = self.check_expr(*e, None);
                    } else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::TYPE_MISMATCH,
                                self.arena.expr_span(*e),
                                "incompatible types: bad return type in lambda expression",
                            )
                            .with_help(
                                "this functional interface expects a `void` method; use a statement expression or a block body `{ ... }`",
                            ),
                        );
                    }
                } else {
                    let expected_ret = if inferring_return && body_sam_ret.is_object() {
                        None
                    } else {
                        Some(&body_sam_ret)
                    };
                    let actual = self.check_expr(*e, expected_ret);
                    self.check_assignable(&body_sam_ret, &actual, *e);
                }
            }
            LambdaBody::Block(b) => self.check_block(b),
        }
        self.pop_scope();
        self.invocation_switch = saved_inv_switch;
        self.switch_contexts = saved_switches;
        self.control_frames = saved_control;
        self.member_context = saved_member_ctx;
        self.return_type = saved_return;
        target_ty
    }

    fn declare_lambda_params(&mut self, params: &LambdaParams, inferred: &[Type]) {
        match params {
            LambdaParams::SingleInferred(id) => {
                let ty = inferred.first().cloned().unwrap_or_else(Type::object);
                self.declare_local(&id.name, ty, false, None, id.span);
            }
            LambdaParams::Inferred(ids) => {
                for (idx, id) in ids.iter().enumerate() {
                    let ty = inferred.get(idx).cloned().unwrap_or_else(Type::object);
                    self.declare_local(&id.name, ty, false, None, id.span);
                }
            }
            LambdaParams::Typed(ps) => {
                for (idx, p) in ps.iter().enumerate() {
                    self.check_typed_annotations(&p.modifiers.annotations, "PARAMETER", &p.ty, 0);
                    self.check_annotations_for_target(&p.varargs_annotations, "TYPE_USE");
                    let ty = if matches!(p.ty, TypeRef::Var(_)) {
                        inferred.get(idx).cloned().unwrap_or_else(Type::object)
                    } else {
                        let mut t = self.resolve_local_or_type_ref(&p.ty);
                        for _ in 0..p.extra_dims {
                            t = Type::Array(Arc::new(t));
                        }
                        if p.is_varargs {
                            t = Type::Array(Arc::new(t));
                        }
                        if let Some(exp_p) = inferred.get(idx)
                            && !t.is_error()
                            && !exp_p.is_error()
                            && t != *exp_p
                            && !(is_subtype(self.table, &t, exp_p)
                                && is_subtype(self.table, exp_p, &t))
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    p.ty.span(),
                                    "incompatible types: incompatible parameter types in lambda expression",
                                )
                                .with_help(format!(
                                    "expected parameter type `{exp_p}`, but found `{t}`"
                                )),
                            );
                        }
                        t
                    };
                    self.declare_local(
                        &p.name.name,
                        ty,
                        p.modifiers.flags.contains(ModifierFlags::FINAL),
                        None,
                        p.name.span,
                    );
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Resolves all six JLS §15.13 method and constructor reference dispatch forms"
    )]
    fn check_method_ref(
        &mut self,
        expr: &Expr,
        receiver: &MethodRefReceiver,
        type_args: &[TypeRef],
        name: &str,
        name_span: Span,
        expected: Option<&Type>,
    ) -> Type {
        let explicit_targs = self.resolve_invocation_type_args(type_args);
        let target_ty = expected.cloned().unwrap_or_else(Type::object);
        let ft = self.table.resolve_functional_interface(&target_ty);

        let (recv_is_type, recv_ty, is_super) = match receiver {
            MethodRefReceiver::Type(tr) => {
                let t = self.resolve_local_or_type_ref(tr);
                (true, t, false)
            }
            MethodRefReceiver::Expr(e) => {
                if let ExprKind::Ident(id) = &self.arena.expr(*e).kind
                    && self.lookup_local(&id.name).is_none()
                    && let Some(sym) = Symbol::lookup(&id.name)
                    && let Some(tv) = self.tv_scope.get(&sym).cloned()
                {
                    (true, tv, false)
                } else {
                    let t = self.check_expr_inner(*e, None, true);
                    let is_t = matches!(self.sema.get_resolution(*e), Some(Resolution::Type(_)));
                    (is_t, t, false)
                }
            }
            MethodRefReceiver::Super(qual, _) => {
                let target = if let Some(qn) = qual {
                    self.resolve_qualified_type_name(qn).unwrap_or_default()
                } else {
                    self.current_class.clone()
                };
                // JLS §15.13.1: `Interface.super::method` targets default methods of that superinterface!
                self.check_receiver(expr, &target, true);
                let sc = if qual.is_some()
                    && let Some(cls) = self.table.get_class(&target)
                    && cls.is_interface()
                {
                    let projected = self.table.get_class(&self.current_class).and_then(|cur| {
                        let cur_ct = default_class_type_with_owner(self.table, &cur);
                        project_supertype(self.table, &cur_ct, cls.internal_name)
                    });
                    Type::Class(projected.unwrap_or_else(|| ClassType::simple(target)))
                } else {
                    self.table
                        .get_class(&target)
                        .and_then(|c| c.super_class.clone())
                        .unwrap_or_else(Type::object)
                };
                (false, sc, true)
            }
        };

        let Some(ft) = ft else {
            match expected {
                None => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            "method reference not expected here",
                        )
                        .with_help(
                            "method references require a functional interface target type (e.g., assign to a typed variable or cast to a functional interface)",
                        ),
                    );
                }
                Some(exp) if !exp.is_error() => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("incompatible types: {exp} is not a functional interface"),
                        )
                        .with_help(format!(
                            "a method reference target must be an interface with exactly one abstract method; `{exp}` is not one"
                        )),
                    );
                }
                Some(_) => {}
            }
            return Type::Error;
        };

        // Array clone has an array-specific public signature with no checked throws.
        // Its JVM result is Object, so codegen inserts a typed adapter.
        if name == "clone" && matches!(recv_ty, Type::Array(_)) {
            let valid_receiver = if recv_is_type {
                matches!(ft.sam_param_types.as_slice(), [arg] if is_assignable(self.table,&recv_ty,arg))
            } else {
                ft.sam_param_types.is_empty()
            };
            if !valid_receiver
                || (ft.sam_return_type != Type::Void
                    && !is_assignable(self.table, &ft.sam_return_type, &recv_ty))
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "incompatible array clone method reference",
                ));
                return Type::Error;
            }
            self.sema.method_ref_targets.insert(
                expr.id,
                MethodRefTarget {
                    functional: ft,
                    implementation_return: recv_ty.clone(),
                    implementation_params: Vec::new(),
                    variable_arity: false,
                    kind: if recv_is_type {
                        MethodRefKind::UnboundInstance
                    } else {
                        MethodRefKind::BoundInstance
                    },
                    owner: recv_ty.descriptor(),
                    method_name: "clone".to_owned(),
                    method_descriptor: "()Ljava/lang/Object;".to_owned(),
                    owner_is_interface: false,
                    is_private: false,
                    target_throws: Vec::new(),
                },
            );
            return target_ty;
        }

        // Array constructor reference: `String[]::new`
        if name == "new"
            && let Type::Array(elem_ty) = &recv_ty
        {
            if is_unchecked_cast_target(elem_ty) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        "generic array creation",
                    )
                    .with_help(
                        "array constructor references require a reifiable element type (for example, `List<?>[]::new` or `Object[]::new`)",
                    ),
                );
                return Type::Error;
            }
            if !matches!(ft.sam_param_types.as_slice(),[arg] if is_assignable(self.table,&Type::Primitive(PrimitiveKind::Int),arg))
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "array constructor reference requires one int argument",
                ));
                return Type::Error;
            }
            if ft.sam_return_type != Type::Void
                && !is_assignable(self.table, &ft.sam_return_type, &recv_ty)
            {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        "bad return type in array constructor reference",
                    )
                    .with_help(format!(
                        "`{recv_ty}` cannot be converted to expected return type `{}`",
                        ft.sam_return_type
                    )),
                );
            }
            self.sema.method_ref_targets.insert(
                expr.id,
                MethodRefTarget {
                    functional: ft,
                    implementation_return: recv_ty.clone(),
                    implementation_params: vec![Type::Primitive(PrimitiveKind::Int)],
                    variable_arity: false,
                    kind: MethodRefKind::ArrayConstructor(recv_ty.clone()),
                    owner: recv_ty.internal_name(),
                    method_name: "new".to_string(),
                    method_descriptor: format!("(I){}", recv_ty.descriptor()),
                    owner_is_interface: false,
                    is_private: false,
                    target_throws: Vec::new(),
                },
            );
            return target_ty;
        }

        if name == "new" && matches!(recv_ty, Type::TypeVar(_)) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    format!("unexpected type: type parameter {recv_ty} cannot be instantiated directly"),
                )
                .with_help(
                    "pass a factory such as `Supplier<T>` instead of a constructor reference on a type variable",
                ),
            );
            return Type::Error;
        }
        let Some(owner_ct) = type_to_class_type_in_table(self.table, &recv_ty) else {
            if !recv_ty.is_error() {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("{recv_ty} cannot be dereferenced"),
                    )
                    .with_help(
                        "method references require a reference type or object expression as the receiver",
                    ),
                );
            }
            return Type::Error;
        };
        if name == "new" {
            let has_diamond = matches!(
                receiver,
                MethodRefReceiver::Type(TypeRef::Named { segments, .. })
                    if segments.iter().any(|s| s.type_args.as_ref().is_some_and(Vec::is_empty))
            );
            if has_diamond {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        "cannot use '<>' in constructor reference",
                    )
                    .with_help(
                        "omit `<>` to infer type arguments (e.g., `ArrayList::new`), or specify explicit type arguments",
                    ),
                );
                return Type::Error;
            }
            if class_type_has_top_level_wildcard(&owner_ct) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("unexpected wildcard in constructor reference: {recv_ty}"),
                    )
                    .with_help(
                        "use concrete type arguments or omit type arguments to infer them from the target type",
                    ),
                );
                return Type::Error;
            }
        }
        if name == "new"
            && let Some(cls) = self.table.get_class_sym(owner_ct.internal_name)
        {
            if let Some(owner) = self.sema.constructor_outer(&cls)
                && !self.has_enclosing_instance(owner)
            {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    expr.span,
                    format!(
                        "an enclosing instance that contains {} is required",
                        cls.internal_name.replace(['/', '$'], ".")
                    ),
                ));
                return Type::Error;
            }
            if cls.kind == ClassKind::Enum {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        "enum types may not be instantiated",
                    )
                    .with_help("enum constants are fixed; constructor references cannot instantiate an enum"),
                );
                return Type::Error;
            }
            if cls.is_abstract() || cls.is_interface() {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!("{} is abstract; cannot be instantiated", cls.simple_name),
                    )
                    .with_help(format!(
                        "reference a constructor of a concrete subclass of `{}`",
                        cls.simple_name
                    )),
                );
                return Type::Error;
            }
        }
        let lookup_name = if name == "new" { "<init>" } else { name };
        let sam_arity = ft.sam_param_types.len();

        // JLS §15.13.1: For an unbound instance method reference on a raw/unparameterized generic class
        // (e.g. `Map.Entry::getKey`, `Set::stream`, `NodeBuilder::join`, `Provider::get`), substitute the
        // receiver class's type parameters from the 1st SAM parameter projected to `owner_ct.internal_name`!
        let unbound_owner_ct: Option<ClassType> = if recv_is_type
            && !is_super
            && name != "new"
            && owner_ct.args.is_empty()
            && sam_arity > 0
            && let Some(first_param) = ft.sam_param_types.first()
            && let Some(first_ct) = type_to_class_type(first_param)
            && let Some(proj) = project_supertype(self.table, &first_ct, owner_ct.internal_name)
            && !proj.args.is_empty()
        {
            Some(proj)
        } else {
            None
        };

        // For a raw generic constructor reference (e.g. `LinkedHashMap::new`, `ArrayList::new`),
        // attach the class's own type parameters so constructor inference solves them from SAM target!
        let raw_generic_ctor = name == "new"
            && owner_ct.args.is_empty()
            && self
                .table
                .get_class(&owner_ct.internal_name)
                .is_some_and(|c| !c.type_params.is_empty());
        if raw_generic_ctor && !explicit_targs.is_empty() {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    expr.span,
                    "cannot specify explicit type arguments on a raw generic constructor reference",
                )
                .with_help(
                    "specify the class type arguments before `::new` (e.g., `ArrayList<String>::new`)",
                ),
            );
            return Type::Error;
        }

        let candidates: Vec<CandidateMethod> =
            if raw_generic_ctor && let Some(cls) = self.table.get_class(&owner_ct.internal_name) {
                let mut self_ty = default_class_type(&cls);
                if let Type::Class(ref mut inner) = self_ty {
                    inner.owner.clone_from(&owner_ct.owner);
                }
                cls.methods
                    .iter()
                    .filter(|m| m.is_constructor() && !m.is_bridge_or_synthetic())
                    .map(|m| diamond_constructor(self.table, &cls, &self_ty, m))
                    .collect()
            } else {
                let mut cands = reference_candidates(self.table, &recv_ty, lookup_name);
                if let Some(proj_ct) = &unbound_owner_ct {
                    // Keep static methods from `owner_ct`, replace instance methods with substituted ones from `proj_ct`!
                    cands.retain(|c| c.symbol.is_static());
                    for c in self.table.collect_methods(proj_ct, lookup_name) {
                        if !c.symbol.is_static() {
                            cands.push(c);
                        }
                    }
                }
                cands
            };

        let owner_module_ok = self
            .table
            .module_accessible(self.file_id, &owner_ct.internal_name);
        let mut candidates = candidates;
        candidates.retain(|c| {
            let access_ok = if name == "new" {
                self.is_member_accessible_for_owner(
                    &c.symbol.owner,
                    c.symbol.access_flags,
                    false,
                    false,
                    c.symbol.owner,
                )
            } else {
                self.is_member_accessible_for_owner(
                    &c.symbol.owner,
                    c.symbol.access_flags,
                    is_super,
                    c.symbol.is_static(),
                    owner_ct.internal_name,
                )
            };
            access_ok
                && (owner_module_ok || self.table.module_accessible(self.file_id, &c.symbol.owner))
        });

        for candidate in &candidates {
            let unbound =
                recv_is_type && !is_super && name != "new" && !candidate.symbol.is_static();
            self.sema
                .record_overload(candidate, sam_arity.saturating_sub(usize::from(unbound)));
        }

        // JLS §15.13.1: for an unbound instance method reference `ReferenceType::m`, the first
        // SAM parameter type must be a reference type that is a subtype of `ReferenceType`
        // (no boxing from primitives, and no mismatched receiver class/type-var/intersection).
        let raw_owner_ty = Type::Class(ClassType {
            internal_name: owner_ct.internal_name,
            args: crate::types::TypeArgs::default(),
            is_raw: true,
            owner: None,
        });
        let unbound_receiver_ok = ft.sam_param_types.first().is_some_and(|p0| {
            p0.is_reference()
                && match &recv_ty {
                    Type::TypeVar(_) | Type::Intersection(_) => {
                        is_subtype(self.table, p0, &recv_ty)
                    }
                    Type::Class(ct) if !ct.is_raw && !ct.args.is_empty() => {
                        is_subtype_unchecked(self.table, p0, &recv_ty)
                    }
                    _ => is_subtype(self.table, p0, &raw_owner_ty),
                }
        });

        let run_search =
            |kind: MethodRefKind, actuals: &[Type], want_static: Option<bool>| -> MRefSearch<'_> {
                for (strict, allow_varargs) in [(true, false), (false, false), (false, true)] {
                    let mut mref_matches: Vec<(&CandidateMethod, Vec<Type>, Type, Option<Type>)> =
                        Vec::new();
                    let mut mref_kinds: Vec<MethodRefKind> = Vec::new();
                    let mut mref_throws: Vec<Vec<Type>> = Vec::new();
                    for cand in &candidates {
                        if let Some(req_static) = want_static
                            && cand.symbol.is_static() != req_static
                        {
                            continue;
                        }
                        if let Some((inst_params, inferred_ret, inst_throws)) =
                            match_method_ref_candidate(
                                self.table,
                                cand,
                                &explicit_targs,
                                actuals,
                                &ft.sam_return_type,
                                strict,
                                allow_varargs,
                            )
                        {
                            let elem = match inst_params.last() {
                                Some(Type::Array(t)) if allow_varargs => Some(t.as_ref().clone()),
                                _ => None,
                            };
                            mref_matches.push((cand, inst_params, inferred_ret, elem));
                            mref_kinds.push(kind.clone());
                            mref_throws.push(inst_throws);
                        }
                    }
                    if !mref_matches.is_empty() {
                        return match select_most_specific(
                            self.table,
                            &mref_matches,
                            allow_varargs,
                            &[],
                            |_, _, _| false,
                        ) {
                            Ok(best_idx) => {
                                if let (Some((cand, params, ret, _)), Some(k), Some(throws)) = (
                                    mref_matches.get(best_idx),
                                    mref_kinds.get(best_idx),
                                    mref_throws.get(best_idx),
                                ) {
                                    MRefSearch::Found((
                                        *cand,
                                        k.clone(),
                                        ret.clone(),
                                        throws.clone(),
                                        params.clone(),
                                        allow_varargs,
                                    ))
                                } else {
                                    MRefSearch::None
                                }
                            }
                            Err((i, j)) => {
                                if let (Some((c1, _, _, _)), Some((c2, _, _, _))) =
                                    (mref_matches.get(i), mref_matches.get(j))
                                {
                                    MRefSearch::Ambiguous(c1, c2)
                                } else {
                                    MRefSearch::None
                                }
                            }
                        };
                    }
                }
                MRefSearch::None
            };

        let emit_ambiguous = |diags: &mut DiagnosticBag,
                              c1: &CandidateMethod,
                              c2: &CandidateMethod| {
            let p1 = c1
                .subst_params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let p2 = c2
                .subst_params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let mut diag = Diagnostic::error(
                DiagnosticCode::OVERLOAD,
                name_span,
                format!("reference to {name} is ambiguous"),
            )
            .with_detail(format!(
                "both method {name}({p1}) in {} and method {name}({p2}) in {} match",
                c1.symbol.owner.replace(['/', '$'], "."),
                c2.symbol.owner.replace(['/', '$'], "."),
            ))
            .with_help(
                "use a lambda expression with explicit parameter types to disambiguate which overload to call",
            );
            if !c1.symbol.span.file.is_synthetic() && c1.symbol.span != name_span {
                diag = diag.with_label(Label::secondary(
                    c1.symbol.span,
                    format!("first matching candidate `{name}({p1})` declared here"),
                ));
            }
            if !c2.symbol.span.file.is_synthetic()
                && c2.symbol.span != name_span
                && c2.symbol.span != c1.symbol.span
            {
                diag = diag.with_label(Label::secondary(
                    c2.symbol.span,
                    format!("second matching candidate `{name}({p2})` declared here"),
                ));
            }
            diags.push(diag);
        };

        let mut chosen = None;
        let mut reported_ambiguous = false;
        if recv_is_type && !is_super && name != "new" {
            // JLS §15.13.1: `ReferenceType::m` runs two independent 3-phase searches (static
            // form vs unbound-instance form); if both find a match in any phase, it is ambiguous!
            let static_res = run_search(
                MethodRefKind::Static,
                ft.sam_param_types.as_slice(),
                Some(true),
            );
            let unbound_res = if sam_arity > 0 && unbound_receiver_ok {
                run_search(
                    MethodRefKind::UnboundInstance,
                    ft.sam_param_types.get(1..).unwrap_or(&[]),
                    Some(false),
                )
            } else {
                MRefSearch::None
            };
            match (static_res, unbound_res) {
                (MRefSearch::Found(s), MRefSearch::Found(u)) => {
                    emit_ambiguous(self.diagnostics, s.0, u.0);
                    reported_ambiguous = true;
                }
                (MRefSearch::Ambiguous(c1, c2), _) | (_, MRefSearch::Ambiguous(c1, c2)) => {
                    emit_ambiguous(self.diagnostics, c1, c2);
                    reported_ambiguous = true;
                }
                (MRefSearch::Found(found), MRefSearch::None)
                | (MRefSearch::None, MRefSearch::Found(found)) => {
                    chosen = Some(found);
                }
                (MRefSearch::None, MRefSearch::None) => {}
            }
        } else {
            let (kind, want_static) = if name == "new" {
                (MethodRefKind::Constructor, None)
            } else if is_super {
                (MethodRefKind::Super, Some(false))
            } else {
                (MethodRefKind::BoundInstance, Some(false))
            };
            match run_search(kind, ft.sam_param_types.as_slice(), want_static) {
                MRefSearch::Found(found) => chosen = Some(found),
                MRefSearch::Ambiguous(c1, c2) => {
                    emit_ambiguous(self.diagnostics, c1, c2);
                    reported_ambiguous = true;
                }
                MRefSearch::None => {}
            }
        }

        if let Some((
            cand,
            kind,
            inferred_ret,
            target_throws,
            implementation_params,
            variable_arity,
        )) = chosen
        {
            if is_super && cand.symbol.is_abstract() {
                self.reject_abstract_super(name_span, cand.symbol.name);
            }
            let ret = if name == "new" && !raw_generic_ctor {
                recv_ty
            } else {
                inferred_ret
            };
            // JLS §15.13.2: every checked exception thrown by the referenced method must be
            // covered by the functional interface's SAM `throws` clause.
            for ex in &target_throws {
                if crate::sema::env::is_checked_exception(self.table, ex)
                    && !crate::sema::env::is_exception_covered(self.table, ex, &ft.sam_throws)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::UNHANDLED_EXCEPTION,
                            expr.span,
                            format!(
                                "unreported exception {ex}; must be caught or declared to be thrown"
                            ),
                        )
                        .with_detail_info(crate::diagnostic::DiagnosticDetail::UnhandledException {
                            exception: ex.to_string(),
                            in_lambda: true,
                        })
                        .with_help(format!(
                            "wrap the call in a lambda with a `try`/`catch ({ex} e)` block, or use a functional interface whose method declares `throws {ex}`"
                        )),
                    );
                }
            }
            let expected_ret = self
                .lambda_ret_override
                .take()
                .unwrap_or_else(|| ft.sam_return_type.clone());
            if expected_ret != Type::Void && !is_assignable(self.table, &expected_ret, &ret) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        format!(
                            "bad return type in method reference: {ret} cannot be converted to {expected_ret}"
                        ),
                    )
                    .with_help(incompatible_types_help(&expected_ret, &ret, true)),
                );
            }
            let qualifier = if is_super && cand.owner_is_interface {
                self.table.get_class_sym(owner_ct.internal_name)
            } else {
                self.accessible_method_owner(cand.symbol.owner, owner_ct.internal_name)
            };
            let descriptor = if cand.symbol.is_polymorphic_signature {
                method_descriptor(&implementation_params, &ret)
            } else {
                cand.symbol.descriptor.as_str().to_owned()
            };
            // A usable symbolic owner is sufficient for invoke*, but
            // LambdaMetafactory must also resolve the declaring class.
            if qualifier.is_some() && !is_super {
                self.sema.indirect_method_refs.insert(expr.id);
            }
            let owner = qualifier
                .as_ref()
                .map_or(cand.symbol.owner, |c| c.internal_name);
            let owner_is_interface = qualifier
                .as_ref()
                .map_or(cand.owner_is_interface, |c| c.is_interface());
            if let MethodRefReceiver::Super(Some(qn), _) = receiver {
                self.register_super_accessor(
                    expr.id,
                    qn,
                    &owner,
                    &cand.symbol.name,
                    &descriptor,
                    owner_is_interface,
                );
            }
            if self.table.track_type_uses && !cand.symbol.span.file.is_synthetic() {
                self.sema.type_uses.push((name_span, cand.symbol.span));
            }
            self.sema.method_ref_targets.insert(
                expr.id,
                MethodRefTarget {
                    implementation_return: ret,
                    implementation_params,
                    variable_arity,
                    functional: ft,
                    kind,
                    owner: owner.to_string(),
                    method_name: cand.symbol.name.as_str().to_string(),
                    method_descriptor: descriptor,
                    owner_is_interface,
                    is_private: cand.symbol.is_private(),
                    target_throws,
                },
            );
        } else if !reported_ambiguous {
            let (help, sugg) = if name == "new" {
                (
                    format!(
                        "check that `{}` declares a constructor matching the functional interface parameter types",
                        owner_ct.internal_name.replace(['/', '$'], ".")
                    ),
                    None,
                )
            } else if candidates.is_empty() {
                self.suggest_unresolved_method_info_for_owners(
                    std::slice::from_ref(&owner_ct),
                    name,
                    name_span,
                    false,
                )
            } else {
                (
                    format!(
                        "verify the method parameter types and static vs. instance receiver match `{target_ty}`"
                    ),
                    None,
                )
            };
            let mut diag = Diagnostic::error(
                DiagnosticCode::OVERLOAD,
                name_span,
                format!(
                    "invalid method reference: cannot find matching method {name} in {}",
                    owner_ct.internal_name.replace('/', ".")
                ),
            )
            .with_help(help);
            if let Some(s) = sugg {
                diag = diag.with_suggestion(s);
            }
            self.diagnostics.push(diag);
        }
        target_ty
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles unary negation min-value literals, numeric promotion, constant folding, and inc/dec checks"
    )]
    fn check_unary(&mut self, expr: &Expr, op: UnaryOp, inner: ExprId) -> Type {
        // Special-case `-2147483648` and `-9223372036854775808L` BEFORE `check_literal` complains about overflow!
        if op == UnaryOp::Neg
            && let ExprKind::Literal(lit) = self.arena.expr(inner).kind
        {
            match lit {
                Literal::Int(v) => {
                    self.sema
                        .set_type(inner, Type::Primitive(PrimitiveKind::Int));
                    self.sema
                        .set_const(expr.id, ConstValue::Int(v.wrapping_neg()));
                    return Type::Primitive(PrimitiveKind::Int);
                }
                Literal::NegOnlyIntMin(_) => {
                    self.sema
                        .set_type(inner, Type::Primitive(PrimitiveKind::Int));
                    self.sema.set_const(expr.id, ConstValue::Int(i32::MIN));
                    return Type::Primitive(PrimitiveKind::Int);
                }
                Literal::Long(v) => {
                    self.sema
                        .set_type(inner, Type::Primitive(PrimitiveKind::Long));
                    self.sema
                        .set_const(expr.id, ConstValue::Long(v.wrapping_neg()));
                    return Type::Primitive(PrimitiveKind::Long);
                }
                Literal::NegOnlyLongMin(_) => {
                    self.sema
                        .set_type(inner, Type::Primitive(PrimitiveKind::Long));
                    self.sema.set_const(expr.id, ConstValue::Long(i64::MIN));
                    return Type::Primitive(PrimitiveKind::Long);
                }
                Literal::InvalidInt { raw, is_long } => {
                    if is_long {
                        let msg = parse_long_literal(raw.as_str(), true)
                            .err()
                            .unwrap_or_else(|| format!("integer number too large: -{raw}"));
                        self.diagnostics.push(
                            Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, expr.span, msg)
                                .with_help(
                                    "`long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)",
                                ),
                        );
                        return Type::Primitive(PrimitiveKind::Long);
                    }
                    let msg = parse_int_literal(raw.as_str(), true)
                        .err()
                        .unwrap_or_else(|| format!("integer number too large: -{raw}"));
                    self.diagnostics.push(
                        Diagnostic::error(DiagnosticCode::TYPE_MISMATCH, expr.span, msg)
                            .with_help(
                                "append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)",
                            ),
                    );
                    return Type::Primitive(PrimitiveKind::Int);
                }
                _ => {}
            }
        }

        let inner_ty = self.check_expr(inner, None);
        if inner_ty.contains_error() {
            return Type::Error;
        }
        let prim = self.operand_primitive(&inner_ty);
        let result = match op {
            UnaryOp::LogNot => {
                if prim != Some(PrimitiveKind::Boolean) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand type {inner_ty} for unary operator '!'"),
                        )
                        .with_help(
                            "logical negation `!` requires a `boolean` operand (compare explicitly, e.g., `x == 0` or `obj == null`)",
                        ),
                    );
                }
                Type::Primitive(PrimitiveKind::Boolean)
            }
            UnaryOp::BitNot => {
                if let Some(p) = prim
                    && Type::Primitive(p).is_integral()
                {
                    Type::Primitive(unary_numeric_promotion(p))
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand type {inner_ty} for unary operator '~'"),
                        )
                        .with_help(
                            "bitwise complement `~` requires an integral operand (`byte`, `short`, `char`, `int`, or `long`)",
                        ),
                    );
                    Type::Primitive(PrimitiveKind::Int)
                }
            }
            UnaryOp::Plus | UnaryOp::Neg => {
                if let Some(p) = prim
                    && Type::Primitive(p).is_numeric()
                {
                    Type::Primitive(unary_numeric_promotion(p))
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand type {inner_ty} for unary operator"),
                        )
                        .with_help("unary `+` and `-` require a numeric operand"),
                    );
                    Type::Error
                }
            }
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                self.check_variable_write(inner, false);
                if let Some(p) = prim
                    && Type::Primitive(p).is_numeric()
                {
                    inner_ty
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand type {inner_ty} for increment/decrement"),
                        )
                        .with_help("`++` and `--` require a numeric variable"),
                    );
                    Type::Error
                }
            }
        };
        if let Some(cv) = self
            .sema
            .get_const(inner)
            .and_then(|v| eval_const_unary(op, v))
        {
            self.sema.set_const(expr.id, cv);
        }
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checks all JLS §15.17-§15.24 binary operator typing and promotion rules"
    )]
    fn check_binary(&mut self, expr: &Expr, op: BinaryOp, left: ExprId, right: ExprId) -> Type {
        let lt = self.check_expr(left, None);
        // Short-circuit `&&` / `||`: JLS §6.3.1 flow-scoped pattern variables on RHS!
        let rt = if matches!(op, BinaryOp::LogAnd | BinaryOp::LogOr) {
            self.check_alternative_bindings(left, right, op == BinaryOp::LogOr);
            self.push_scope();
            self.bind_pattern_outcome(left, op == BinaryOp::LogAnd);
            let r = self.check_expr(right, None);
            self.pop_scope();
            r
        } else {
            self.check_expr(right, None)
        };

        if lt.contains_error() || rt.contains_error() {
            return Type::Error;
        }

        // String concatenation (`+` when either side is `java.lang.String`).
        // Move constant children in-place so long `+` chains run in O(N) time and memory!
        if op == BinaryOp::Add && (lt.is_string() || rt.is_string()) {
            if lt == Type::Void || rt == Type::Void {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr.span,
                        "'void' type not allowed here",
                    )
                    .with_help("a `void` method does not return a value that can be concatenated"),
                );
                return Type::Error;
            }
            if self.sema.get_const(left).is_some()
                && self.sema.get_const(right).is_some()
                && let (Some(lv), Some(rv)) =
                    (self.sema.take_const(left), self.sema.take_const(right))
                && let Some(cv) = eval_const_binary_owned(BinaryOp::Add, lv, rv)
            {
                self.sema.set_const(expr.id, cv);
            }
            return Type::string();
        }

        let lp = self.operand_primitive(&lt);
        let rp = self.operand_primitive(&rt);

        let result = match op {
            BinaryOp::LogAnd | BinaryOp::LogOr => {
                if lp != Some(PrimitiveKind::Boolean) || rp != Some(PrimitiveKind::Boolean) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand types for binary operator: {lt}, {rt}"),
                        )
                        .with_help(
                            "logical `&&` and `||` require `boolean` operands on both sides",
                        ),
                    );
                }
                Type::Primitive(PrimitiveKind::Boolean)
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                let valid = if lt.is_reference() && rt.is_reference() {
                    is_castable(self.table, &lt, &rt) || is_castable(self.table, &rt, &lt)
                } else {
                    match (lp, rp) {
                        (Some(PrimitiveKind::Boolean), Some(PrimitiveKind::Boolean)) => true,
                        (Some(a), Some(b)) => {
                            Type::Primitive(a).is_numeric() && Type::Primitive(b).is_numeric()
                        }
                        _ => false,
                    }
                };
                if !valid {
                    let help = if (lt.is_string() && rt.is_numeric())
                        || (rt.is_string() && lt.is_numeric())
                    {
                        "convert both operands to the same type (e.g., `String.valueOf(...)` or `Integer.parseInt(...)`) and compare `String`s with `.equals(...)`"
                    } else if lt.is_reference() && rt.is_reference() {
                        "unrelated reference types cannot be compared with `==` / `!=`; use `.equals(...)` if checking value equality"
                    } else {
                        "both operands of `==` / `!=` must be compatible numeric, `boolean`, or reference types"
                    };
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("incomparable types: {lt} and {rt}"),
                        )
                        .with_help(help),
                    );
                }
                Type::Primitive(PrimitiveKind::Boolean)
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let both_numeric = matches!(
                    (lp, rp),
                    (Some(a), Some(b))
                        if Type::Primitive(a).is_numeric() && Type::Primitive(b).is_numeric()
                );
                if !both_numeric {
                    let help = if lt.is_reference() && rt.is_reference() {
                        "relational operators (`<`, `<=`, `>`, `>=`) only work on numeric types; use `.compareTo(...)` for `Comparable` objects"
                    } else {
                        "relational operators (`<`, `<=`, `>`, `>=`) require numeric operands on both sides"
                    };
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand types for comparison: {lt}, {rt}"),
                        )
                        .with_help(help),
                    );
                }
                Type::Primitive(PrimitiveKind::Boolean)
            }
            BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr => {
                if let (Some(a), Some(b)) = (lp, rp)
                    && Type::Primitive(a).is_integral()
                    && Type::Primitive(b).is_integral()
                {
                    Type::Primitive(unary_numeric_promotion(a))
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand types for shift operator: {lt}, {rt}"),
                        )
                        .with_help(
                            "shift operators (`<<`, `>>`, `>>>`) require integral operands (`byte`, `short`, `char`, `int`, or `long`)",
                        ),
                    );
                    Type::Primitive(PrimitiveKind::Int)
                }
            }
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => match (lp, rp) {
                (Some(PrimitiveKind::Boolean), Some(PrimitiveKind::Boolean)) => {
                    Type::Primitive(PrimitiveKind::Boolean)
                }
                (Some(a), Some(b))
                    if Type::Primitive(a).is_integral() && Type::Primitive(b).is_integral() =>
                {
                    Type::Primitive(binary_numeric_promotion(a, b))
                }
                _ => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand types for bitwise operator: {lt}, {rt}"),
                        )
                        .with_help(
                            "bitwise `&`, `|`, and `^` require either two integral operands or two `boolean` operands",
                        ),
                    );
                    Type::Error
                }
            },
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                if let (Some(a), Some(b)) = (lp, rp)
                    && Type::Primitive(a).is_numeric()
                    && Type::Primitive(b).is_numeric()
                {
                    if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                        && Type::Primitive(a).is_integral()
                        && Type::Primitive(b).is_integral()
                        && self.sema.get_const(right).is_some_and(|cv| {
                            matches!(
                                cv,
                                ConstValue::Byte(0)
                                    | ConstValue::Short(0)
                                    | ConstValue::Char(0)
                                    | ConstValue::Int(0)
                                    | ConstValue::Long(0)
                            )
                        })
                    {
                        self.emit_lint_warning("divzero", expr.span, "division by zero");
                    }
                    Type::Primitive(binary_numeric_promotion(a, b))
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            expr.span,
                            format!("bad operand types for arithmetic operator: {lt}, {rt}"),
                        )
                        .with_help("arithmetic operators require numeric operands on both sides"),
                    );
                    Type::Error
                }
            }
        };

        if let (Some(lv), Some(rv)) = (self.sema.get_const(left), self.sema.get_const(right))
            && let Some(cv) = eval_const_binary(op, lv, rv)
        {
            self.sema.set_const(expr.id, cv);
        }
        result
    }

    fn check_assign(
        &mut self,
        expr_span: Span,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
    ) -> Type {
        let saved_inv_switch = self.invocation_switch.take();
        let saved_target = self.early_target;
        if op == AssignOp::Assign
            && (!self.early
                || self.version.supports_flexible_constructors()
                    && matches!(self.member_context, MemberContext::Constructor))
        {
            self.early_target = Some(strip_parens(self.arena, target));
        }
        let lhs_ty = self.check_expr(target, None);
        self.early_target = saved_target;
        let rhs_expected = (op == AssignOp::Assign).then_some(&lhs_ty);
        let rhs_ty = self.check_expr(value, rhs_expected);
        self.invocation_switch = saved_inv_switch;

        // Verify target is a variable (local, field, or array element) and not `final` (for locals/fields).
        self.check_variable_write(target, op == AssignOp::Assign);

        if op == AssignOp::Assign {
            self.check_assignable(&lhs_ty, &rhs_ty, value);
        } else if rhs_ty == Type::Void {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    self.arena.expr_span(value),
                    "'void' type not allowed here",
                )
                .with_help("a `void` expression does not produce a value to assign"),
            );
        } else if !lhs_ty.is_error() && !rhs_ty.is_error() {
            // JLS §15.26.2: validate compound assignment operand types (`E1 = (T)((E1) op (E2))`).
            let lp = self.operand_primitive(&lhs_ty);
            let rp = self.operand_primitive(&rhs_ty);
            let valid = match op {
                AssignOp::AddAssign => {
                    if lhs_ty.is_string() || rhs_ty.is_string() {
                        match &lhs_ty {
                            Type::TypeVar(tv) => {
                                is_subtype(self.table, &Type::string(), &tv.upper_bound)
                            }
                            _ => is_subtype(self.table, &Type::string(), &lhs_ty),
                        }
                    } else {
                        lp.is_some_and(|p| Type::Primitive(p).is_numeric())
                            && rp.is_some_and(|p| Type::Primitive(p).is_numeric())
                    }
                }
                AssignOp::SubAssign
                | AssignOp::MulAssign
                | AssignOp::DivAssign
                | AssignOp::RemAssign => {
                    lp.is_some_and(|p| Type::Primitive(p).is_numeric())
                        && rp.is_some_and(|p| Type::Primitive(p).is_numeric())
                }
                AssignOp::ShlAssign | AssignOp::ShrAssign | AssignOp::UshrAssign => {
                    lp.is_some_and(|p| Type::Primitive(p).is_integral())
                        && rp.is_some_and(|p| Type::Primitive(p).is_integral())
                }
                AssignOp::BitAndAssign | AssignOp::BitOrAssign | AssignOp::BitXorAssign => {
                    matches!(
                        (lp, rp),
                        (Some(PrimitiveKind::Boolean), Some(PrimitiveKind::Boolean))
                    ) || (lp.is_some_and(|p| Type::Primitive(p).is_integral())
                        && rp.is_some_and(|p| Type::Primitive(p).is_integral()))
                }
                AssignOp::Assign => true,
            };
            // A primitive compound assignment permits implicit narrowing. A
            // wrapper must instead accept the promoted value by boxing alone.
            let fits_wrapper = match (lhs_ty.unboxed(), rp) {
                (Some(left), Some(right)) if left != PrimitiveKind::Boolean => {
                    let promoted = if matches!(
                        op,
                        AssignOp::ShlAssign | AssignOp::ShrAssign | AssignOp::UshrAssign
                    ) {
                        unary_numeric_promotion(left)
                    } else {
                        binary_numeric_promotion(left, right)
                    };
                    promoted == left
                }
                _ => true,
            };
            if !valid || !fits_wrapper {
                let help = if op == AssignOp::AddAssign && rhs_ty.is_string() {
                    format!(
                        "`+=` with a `String` right-hand side is only valid when the target is `String` or a supertype of `String`, not `{lhs_ty}`"
                    )
                } else {
                    format!(
                        "ensure `{lhs_ty}` and `{rhs_ty}` are compatible operand types for this compound assignment operator"
                    )
                };
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        expr_span,
                        format!("bad operand types for compound assignment: {lhs_ty}, {rhs_ty}"),
                    )
                    .with_help(help),
                );
            }
        }
        lhs_ty
    }

    /// Validate that `target` is an assignable variable (local, field, or array element) and
    /// enforce JLS §8.3.1.2 / §15.26 / §15.14 finality rules for locals, parameters, and fields.
    #[expect(
        clippy::too_many_lines,
        reason = "Validates local, simple field, qualified field, and array-length finality rules"
    )]
    fn check_variable_write(&mut self, target: ExprId, is_plain_assign: bool) {
        let unwrapped_target = strip_parens(self.arena, target);
        let target_expr = self.arena.expr(unwrapped_target);
        let res = self.sema.get_resolution(unwrapped_target).cloned();
        match &target_expr.kind {
            ExprKind::Ident(id) => match res {
                Some(Resolution::Local { decl_span, .. }) => {
                    self.sema.precise_rethrow_params.remove(&decl_span);
                    if let Some(binding) = self.lookup_local(&id.name)
                        && binding.is_final
                        && (!binding.is_blank_final
                            || !is_plain_assign
                            || self.lookup_own_local(&id.name).is_none())
                    {
                        let mut diag = Diagnostic::error(
                            DiagnosticCode::FLOW,
                            target_expr.span,
                            format!("cannot assign a value to final variable {}", id.name),
                        )
                        .with_help(format!(
                            "remove `final` from `{}` if it needs to be reassigned",
                            id.name
                        ));
                        if !binding.decl_span.file.is_synthetic()
                            && binding.decl_span != target_expr.span
                        {
                            diag = diag.with_label(Label::secondary(
                                binding.decl_span,
                                "declared `final` here",
                            ));
                        }
                        self.diagnostics.push(diag);
                    }
                }
                Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ..
                }) => {
                    let owner = self.sema.field_declaration_owner(unwrapped_target, owner);
                    if let Some(cls) = self.table.get_class_sym(owner)
                        && let Some(field) = cls.find_field(name)
                        && field.is_final()
                    {
                        let can_init_blank = is_plain_assign
                            && !field.has_initializer
                            && owner.as_str() == self.current_class
                            && if is_static {
                                matches!(
                                    self.member_context,
                                    MemberContext::StaticInit
                                        | MemberContext::FieldInit { is_static: true }
                                )
                            } else {
                                matches!(
                                    self.member_context,
                                    MemberContext::Constructor
                                        | MemberContext::InstanceInit
                                        | MemberContext::FieldInit { is_static: false }
                                )
                            };
                        if !can_init_blank {
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::FLOW,
                                target_expr.span,
                                format!("cannot assign a value to final variable {name}"),
                            )
                            .with_help(format!(
                                "remove `final` from `{name}` or assign it only once in an initializer or constructor"
                            ));
                            if !field.span.file.is_synthetic() && field.span != target_expr.span {
                                diag = diag.with_label(Label::secondary(
                                    field.span,
                                    "declared `final` here",
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                    }
                }
                Some(Resolution::Type(_) | Resolution::Package(_)) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(target),
                            "unexpected type: required variable, found value",
                        )
                        .with_help(
                            "the left-hand side of an assignment must be a variable, field, or array element",
                        ),
                    );
                }
                _ => {}
            },
            ExprKind::FieldAccess { receiver, .. } => match res {
                Some(Resolution::ArrayLength) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            target_expr.span,
                            "cannot assign a value to final variable length",
                        )
                        .with_help(
                            "an array's `length` is fixed at creation; allocate a new array (e.g., `Arrays.copyOf(...)`) to resize it",
                        ),
                    );
                }
                Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ..
                }) => {
                    let owner = self.sema.field_declaration_owner(unwrapped_target, owner);
                    if let Some(cls) = self.table.get_class_sym(owner)
                        && let Some(field) = cls.find_field(name)
                        && field.is_final()
                    {
                        // JLS §16: blank final fields may only be assigned via simple name or
                        // unparenthesized `this.field` (never `ClassName.X` or `(this).x`).
                        let valid_qual = !is_static
                            && matches!(self.arena.expr(*receiver).kind, ExprKind::This(None));
                        let can_init_blank = is_plain_assign
                            && !field.has_initializer
                            && owner.as_str() == self.current_class
                            && valid_qual
                            && if is_static {
                                matches!(
                                    self.member_context,
                                    MemberContext::StaticInit
                                        | MemberContext::FieldInit { is_static: true }
                                )
                            } else {
                                matches!(
                                    self.member_context,
                                    MemberContext::Constructor
                                        | MemberContext::InstanceInit
                                        | MemberContext::FieldInit { is_static: false }
                                )
                            };
                        if !can_init_blank {
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::FLOW,
                                target_expr.span,
                                format!("cannot assign a value to final variable {name}"),
                            )
                            .with_help(format!(
                                "remove `final` from `{name}` or assign it only once in an initializer or constructor"
                            ));
                            if !field.span.file.is_synthetic() && field.span != target_expr.span {
                                diag = diag.with_label(Label::secondary(
                                    field.span,
                                    "declared `final` here",
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                    }
                }
                Some(Resolution::Type(_) | Resolution::Package(_)) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::TYPE_MISMATCH,
                            self.arena.expr_span(target),
                            "unexpected type: required variable, found value",
                        )
                        .with_help(
                            "the left-hand side of an assignment must be a variable, field, or array element",
                        ),
                    );
                }
                _ => {}
            },
            ExprKind::ArrayAccess { .. } | ExprKind::Error => {}
            _ => {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::TYPE_MISMATCH,
                        self.arena.expr_span(target),
                        "unexpected type: required variable, found value",
                    )
                    .with_help(
                        "the left-hand side of an assignment must be a variable, field, or array element",
                    ),
                );
            }
        }
    }

    fn assignment_conversion(&self, target: &Type, source: &Type) -> bool {
        if self.version.supports_generics() {
            is_assignable(self.table, target, source)
        } else {
            is_subtype_unchecked(self.table, source, target)
        }
    }

    fn returns_method_variable(&self, id: ExprId) -> bool {
        let stripped = strip_parens(self.arena, id);
        if !matches!(self.arena.expr(stripped).kind, ExprKind::MethodCall(_)) {
            return false;
        }
        let Some(Resolution::Method(call)) = self.sema.get_resolution(stripped) else {
            return false;
        };
        let owner_ct = ClassType::simple_sym(call.owner);
        self.table
            .collect_methods(&owner_ct, call.name.as_str())
            .iter()
            .any(|cand| {
                let m = &cand.symbol;
                m.name == call.name
                    && m.descriptor == call.descriptor
                    && matches!(&m.return_type, Type::TypeVar(tv)
                        if m.type_params.iter().any(|tp| tp.name == tv.name))
            })
    }

    fn classify_switch_operands(
        &mut self,
        left: ExprId,
        lt: &mut Type,
        right: ExprId,
        rt: &mut Type,
    ) {
        let standalone = |id| {
            let expr = self.arena.expr(strip_parens(self.arena, id));
            match &expr.kind {
                ExprKind::Switch(sw) => {
                    let arms = self.switch_results.get(&sw.span)?;
                    arms.iter()
                        .all(|(id, ty)| {
                            self.operand_primitive(ty).is_some()
                                && !self.returns_method_variable(*id)
                        })
                        .then(|| self.standalone_switch_type(arms))
                }
                _ => None,
            }
        };
        let l = standalone(left);
        let r = standalone(right);
        if l.is_none() && r.is_none() {
            return;
        }
        let category = |id, ty: &Type| {
            self.operand_primitive(ty)
                .filter(|_| !self.returns_method_variable(id))
                .map(|p| p == PrimitiveKind::Boolean)
        };
        let Some(kind) = category(left, l.as_ref().unwrap_or(lt)) else {
            return;
        };
        if category(right, r.as_ref().unwrap_or(rt)) != Some(kind) {
            return;
        }
        // Both operands are numeric or both boolean. There is no target.
        for (mut id, ty, candidate) in [(left, lt, l), (right, rt, r)] {
            if let Some(candidate) = candidate {
                *ty = candidate;
                loop {
                    self.sema.set_type(id, ty.clone());
                    let ExprKind::Paren(inner) = self.arena.expr(id).kind else {
                        break;
                    };
                    id = inner;
                }
            }
        }
    }

    fn operand_primitive(&self, ty: &Type) -> Option<PrimitiveKind> {
        match ty {
            Type::Primitive(p) => Some(*p),
            _ if self.version.supports_generics() => ty.unboxed(),
            _ => None,
        }
    }

    fn is_assignable_with_const(
        &self,
        target: &Type,
        source: &Type,
        value_expr_id: ExprId,
    ) -> bool {
        if self.assignment_conversion(target, source) {
            return true;
        }
        // JLS §5.2: narrowing primitive conversion (and optional boxing when source -> target is
        // strictly narrowing per §5.1.3, never widening+boxing like `byte -> Short`).
        if let Some(cv) = self.sema.get_const(value_expr_id)
            && let Some(iv) = cv.as_i32()
            && (is_constant_narrowing_assignable(target, iv)
                || self.version.supports_generics()
                    && target.unboxed().is_some_and(|p| {
                        is_narrowing_primitive_for_boxing(source, p)
                            && is_constant_narrowing_assignable(&Type::Primitive(p), iv)
                    }))
        {
            return true;
        }
        false
    }

    fn check_assignable(&mut self, target: &Type, source: &Type, value_expr_id: ExprId) {
        if target.contains_error() || source.contains_error() {
            return;
        }
        if self.assignment_conversion(target, source) {
            if self.lint_enabled && is_unchecked_raw_conversion(self.table, target, source) {
                self.emit_lint_warning(
                    "unchecked",
                    self.arena.expr_span(value_expr_id),
                    format!("unchecked conversion: required {target}, found {source}"),
                );
            }
            return;
        }
        if self.is_assignable_with_const(target, source, value_expr_id) {
            return;
        }
        let value_expr = self.arena.expr(value_expr_id);
        let target_str = target.to_string();
        let source_str = source.to_string();
        let mut diag = Diagnostic::error(
            DiagnosticCode::INCOMPATIBLE_TYPES,
            value_expr.span,
            format!("incompatible types: {source_str} cannot be converted to {target_str}"),
        )
        .with_detail_info(crate::diagnostic::DiagnosticDetail::IncompatibleTypes {
            expected: target_str,
            found: source_str,
            expr_span: value_expr.span,
        })
        .with_help(incompatible_types_help(target, source, true));
        let needs_cast_parens = matches!(
            value_expr.kind,
            ExprKind::Binary { .. }
                | ExprKind::Conditional { .. }
                | ExprKind::Assign { .. }
                | ExprKind::InstanceOf(_)
                | ExprKind::Lambda(_)
                | ExprKind::Switch(_)
        );
        if let Some(sugg) = incompatible_types_suggestion(
            self.table,
            target,
            source,
            value_expr.span,
            needs_cast_parens,
        ) {
            diag = diag.with_suggestion(sugg);
        }
        self.diagnostics.push(diag);
    }

    fn check_boolean(&mut self, ty: &Type, span: Span) {
        if ty.contains_error() || self.operand_primitive(ty) == Some(PrimitiveKind::Boolean) {
            return;
        }
        let ty_str = ty.to_string();
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::INCOMPATIBLE_TYPES,
                span,
                format!("incompatible types: {ty_str} cannot be converted to boolean"),
            )
            .with_detail_info(crate::diagnostic::DiagnosticDetail::IncompatibleTypes {
                expected: "boolean".to_string(),
                found: ty_str,
                expr_span: span,
            })
            .with_help(
                "conditions must evaluate to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)",
            ),
        );
    }

    fn has_enclosing_instance(&self, owner: Symbol) -> bool {
        if self.in_static_context {
            return false;
        }
        let current = Symbol::intern(&self.current_class);
        let mut next = Some(current);
        while let Some(name) = next {
            let unavailable = self.early && name == current || self.early_enclosing.contains(&name);
            if !unavailable && is_erased_subtype(self.table, name, owner) {
                return true;
            }
            next = self
                .table
                .get_class_sym(name)
                .filter(|c| c.needs_outer_this())
                .and_then(|c| c.enclosing_class);
        }
        false
    }

    fn extract_iterable_element(&mut self, iter_ty: &Type, span: Span) -> Type {
        if let Some(elem) = crate::types::hierarchy::iterable_element(self.table, iter_ty) {
            return elem;
        }
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::TYPE_MISMATCH,
                span,
                format!("for-each not applicable to expression type {iter_ty}"),
            )
            .with_help(
                "enhanced `for` loops require an array or a type implementing `java.lang.Iterable`",
            ),
        );
        Type::Error
    }

    /// Walk `start` and its supertypes (bounded) for error-path fuzzy member suggestions.
    fn collect_hierarchy_classes(&self, start: Symbol) -> Vec<Arc<ClassSymbol>> {
        let mut out = Vec::new();
        let mut visited = AHashSet::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(start);
        while let Some(sym) = queue.pop_front() {
            if out.len() >= 64 || !visited.insert(sym) {
                continue;
            }
            let Some(cls) = self.table.get_class_sym(sym) else {
                continue;
            };
            if let Some(Type::Class(sc)) = &cls.super_class {
                queue.push_back(sc.internal_name);
            }
            for iface in &cls.interfaces {
                if let Type::Class(ic) = iface {
                    queue.push_back(ic.internal_name);
                }
            }
            out.push(cls);
        }
        out
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Collects local, field, static-import, type-import, and method-call-parens suggestions in priority order"
    )]
    fn suggest_unresolved_ident_infos(&self, name: &str, span: Span) -> (String, Vec<Suggestion>) {
        let mut candidates: Vec<&str> = Vec::new();
        candidates.extend(
            self.locals
                .iter()
                .rev()
                .chain(self.enclosing_locals.iter().rev())
                .map(|b| b.name.as_str()),
        );
        let mut owner_classes: Vec<Arc<ClassSymbol>> = Vec::new();
        let mut cur = Symbol::lookup(&self.current_class);
        let mut depth = 0usize;
        while let Some(cls_sym) = cur {
            if depth >= 16 {
                break;
            }
            depth += 1;
            let hier = self.collect_hierarchy_classes(cls_sym);
            let next_enc = hier.first().and_then(|c| c.enclosing_class);
            owner_classes.extend(hier);
            cur = next_enc;
        }
        for cls in &owner_classes {
            for f in &cls.fields {
                let fn_str = f.name.as_str();
                if !fn_str.contains('$')
                    && (!self.in_static_context || f.is_static())
                    && self.is_member_accessible(&f.owner, f.access_flags, false)
                {
                    candidates.push(fn_str);
                }
            }
        }
        if let Some(scope) = self.table.import_scopes.get(&self.file_id) {
            for k in scope.single_statics.keys() {
                candidates.push(k.as_str());
            }
        }
        if let Some(suggestion) = suggest_similar_name(name, candidates.iter().copied()) {
            let suggs = (!span.file.is_synthetic())
                .then(|| {
                    Suggestion::new(
                        span,
                        suggestion,
                        format!("rename to `{suggestion}`"),
                        Applicability::MaybeIncorrect,
                    )
                })
                .into_iter()
                .collect();
            return (format!("did you mean `{suggestion}`?"), suggs);
        }
        if name.chars().next().is_some_and(char::is_uppercase) {
            let (help, suggs) = crate::sema::enter::suggest_unresolved_type_infos(
                &[name],
                span,
                &self.current_class,
                self.file_id,
                self.table,
            );
            if !suggs.is_empty() {
                return (help, suggs);
            }
        }
        let mut has_any_method = false;
        let mut has_zero_arg_method = false;
        for cls in &owner_classes {
            for m in &cls.methods {
                if !m.is_constructor()
                    && !m.is_bridge_or_synthetic()
                    && m.name.as_str() == name
                    && (!self.in_static_context || m.is_static())
                    && self.is_member_accessible(&m.owner, m.access_flags, false)
                {
                    has_any_method = true;
                    if m.params.is_empty() || (m.is_varargs() && m.params.len() == 1) {
                        has_zero_arg_method = true;
                    }
                }
            }
        }
        if has_any_method {
            let suggs = (has_zero_arg_method && !span.file.is_synthetic())
                .then(|| {
                    let end = Span::new(span.file, TextRange::new(span.range.end, span.range.end));
                    Suggestion::new(
                        end,
                        "()",
                        format!("add `()` to call `{name}()`"),
                        Applicability::MaybeIncorrect,
                    )
                })
                .into_iter()
                .collect();
            return (
                format!("there is a method named `{name}(...)` in scope; did you forget `()`?"),
                suggs,
            );
        }
        (
            format!("declare `{name}` as a local variable, parameter, or field before using it"),
            Vec::new(),
        )
    }

    fn suggest_unresolved_field_info(
        &self,
        owner_ct: &ClassType,
        name: &str,
        span: Span,
        static_only: bool,
    ) -> (String, Option<Suggestion>) {
        let classes = self.collect_hierarchy_classes(owner_ct.internal_name);
        let mut candidates: Vec<&str> = Vec::new();
        for cls in &classes {
            for f in &cls.fields {
                let fn_str = f.name.as_str();
                if !fn_str.contains('$')
                    && (!static_only || f.is_static())
                    && self.is_member_accessible(&f.owner, f.access_flags, false)
                {
                    candidates.push(fn_str);
                }
            }
        }
        if let Some(suggestion) = suggest_similar_name(name, candidates.iter().copied()) {
            let sugg = (!span.file.is_synthetic()).then(|| {
                Suggestion::new(
                    span,
                    suggestion,
                    format!("rename to `{suggestion}`"),
                    Applicability::MaybeIncorrect,
                )
            });
            return (format!("did you mean `{suggestion}`?"), sugg);
        }
        let matching_methods: Vec<_> = self
            .table
            .collect_methods(owner_ct, name)
            .into_iter()
            .filter(|c| {
                (!static_only || c.symbol.is_static())
                    && self.is_member_accessible(&c.symbol.owner, c.symbol.access_flags, false)
            })
            .collect();
        let has_matching_method = !matching_methods.is_empty();
        let has_zero_arg_method = matching_methods.iter().any(|c| {
            c.subst_params.is_empty() || (c.symbol.is_varargs() && c.subst_params.len() == 1)
        });
        let owner_disp = owner_ct.internal_name.replace(['/', '$'], ".");
        if has_matching_method {
            let sugg = (has_zero_arg_method && !span.file.is_synthetic()).then(|| {
                let end = Span::new(span.file, TextRange::new(span.range.end, span.range.end));
                Suggestion::new(
                    end,
                    "()",
                    format!("add `()` to call `{name}()`"),
                    Applicability::MaybeIncorrect,
                )
            });
            return (
                format!(
                    "there is a method named `{name}(...)` on `{owner_disp}`; did you forget `()`?"
                ),
                sugg,
            );
        }
        (
            format!("check the field name and visibility on `{owner_disp}`"),
            None,
        )
    }

    fn suggest_unresolved_method_info_for_owners(
        &self,
        owners: &[ClassType],
        name: &str,
        span: Span,
        static_only: bool,
    ) -> (String, Option<Suggestion>) {
        let mut classes = Vec::new();
        for owner_ct in owners {
            classes.extend(self.collect_hierarchy_classes(owner_ct.internal_name));
        }
        let mut candidates: Vec<&str> = Vec::new();
        let mut has_field = false;
        for cls in &classes {
            for m in &cls.methods {
                let mn = m.name.as_str();
                if !m.is_constructor()
                    && !m.is_bridge_or_synthetic()
                    && !mn.contains('$')
                    && (!static_only || m.is_static())
                    && self.is_member_accessible(&m.owner, m.access_flags, false)
                {
                    candidates.push(mn);
                }
            }
            if !has_field
                && cls.fields.iter().any(|f| {
                    f.name.as_str() == name
                        && (!static_only || f.is_static())
                        && self.is_member_accessible(&f.owner, f.access_flags, false)
                })
            {
                has_field = true;
            }
        }
        if let Some(suggestion) = suggest_similar_name(name, candidates.iter().copied()) {
            let sugg = (!span.file.is_synthetic()).then(|| {
                Suggestion::new(
                    span,
                    suggestion,
                    format!("rename to `{suggestion}`"),
                    Applicability::MaybeIncorrect,
                )
            });
            return (format!("did you mean `{suggestion}(...)`?"), sugg);
        }
        if has_field {
            return (
                format!("there is a field named `{name}` on this type; remove `()` to access it"),
                None,
            );
        }
        (
            format!("check the method name, receiver type, and visibility for `{name}`"),
            None,
        )
    }

    fn suggest_unresolved_unqualified_method_info(
        &self,
        name: &str,
        span: Span,
        call_span: Span,
        args_empty: bool,
        is_stmt_expr: bool,
    ) -> (String, Option<Suggestion>) {
        let mut classes = Vec::new();
        let mut cur = Symbol::lookup(&self.current_class);
        let mut depth = 0usize;
        while let Some(cls_sym) = cur {
            if depth >= 16 {
                break;
            }
            depth += 1;
            let hier = self.collect_hierarchy_classes(cls_sym);
            let next_enc = hier.first().and_then(|c| c.enclosing_class);
            classes.extend(hier);
            cur = next_enc;
        }
        if let Some(scope) = self.table.import_scopes.get(&self.file_id) {
            for owner in &scope.static_on_demand {
                if let Some(sym) = Symbol::lookup(owner) {
                    classes.extend(self.collect_hierarchy_classes(sym));
                }
            }
        }
        let mut candidates: Vec<&str> = Vec::new();
        let mut has_field = false;
        for cls in &classes {
            for m in &cls.methods {
                let mn = m.name.as_str();
                if !m.is_constructor()
                    && !m.is_bridge_or_synthetic()
                    && !mn.contains('$')
                    && (!self.in_static_context || m.is_static())
                    && self.is_member_accessible(&m.owner, m.access_flags, false)
                {
                    candidates.push(mn);
                }
            }
            if !has_field
                && cls.fields.iter().any(|f| {
                    f.name.as_str() == name
                        && (!self.in_static_context || f.is_static())
                        && self.is_member_accessible(&f.owner, f.access_flags, false)
                })
            {
                has_field = true;
            }
        }
        if let Some(scope) = self.table.import_scopes.get(&self.file_id) {
            for k in scope.single_statics.keys() {
                candidates.push(k.as_str());
            }
        }
        if let Some(suggestion) = suggest_similar_name(name, candidates.iter().copied()) {
            let sugg = (!span.file.is_synthetic()).then(|| {
                Suggestion::new(
                    span,
                    suggestion,
                    format!("rename to `{suggestion}`"),
                    Applicability::MaybeIncorrect,
                )
            });
            return (format!("did you mean `{suggestion}(...)`?"), sugg);
        }
        if self.lookup_local(name).is_some() || has_field {
            let sugg = (args_empty
                && !is_stmt_expr
                && !span.file.is_synthetic()
                && call_span.file == span.file
                && call_span.range.end > span.range.end)
                .then(|| {
                    Suggestion::new(
                        Span::new(
                            span.file,
                            TextRange::new(span.range.end, call_span.range.end),
                        ),
                        "",
                        format!("remove `()` to access `{name}`"),
                        Applicability::MachineApplicable,
                    )
                });
            return (
                format!(
                    "`{name}` is a variable/field, not a method; remove `()` to access its value"
                ),
                sugg,
            );
        }
        (
            "check the method name or import it statically if it is defined in another class"
                .to_string(),
            None,
        )
    }

    fn missing_switch_cases(
        &mut self,
        sel_ty: &Type,
        sw: &SwitchBlock,
        unguarded_keys: &AHashSet<SwitchCaseKey>,
    ) -> Vec<String> {
        let mut missing = Vec::new();
        if matches!(sel_ty, Type::Primitive(PrimitiveKind::Boolean))
            || sel_ty.unboxed() == Some(PrimitiveKind::Boolean)
        {
            if !unguarded_keys.contains(&SwitchCaseKey::Bool(true)) {
                missing.push("true".to_string());
            }
            if !unguarded_keys.contains(&SwitchCaseKey::Bool(false)) {
                missing.push("false".to_string());
            }
            return missing;
        }
        let Type::Class(ct) = sel_ty else {
            return missing;
        };
        let Some(cls) = self.table.get_class_sym(ct.internal_name) else {
            return missing;
        };
        if cls.kind == ClassKind::Enum {
            for c in &cls.enum_constants {
                if !unguarded_keys
                    .contains(&SwitchCaseKey::Enum(cls.internal_name, Symbol::intern(c)))
                {
                    missing.push(c.clone());
                }
            }
            return missing;
        }
        let is_abstract_or_iface = cls.is_interface() || (cls.access_flags & 0x0400) != 0;
        if is_abstract_or_iface && !cls.permitted_subclasses.is_empty() {
            let subs = cls.permitted_subclasses.clone();
            let mut covered = AHashSet::new();
            let use_unnamed = self.version.supports_unnamed_variables();
            for sub_name in &subs {
                if let PermittedSubtype::Instantiated(sub_inst_ty) =
                    self.instantiate_permitted_subtype(ct, sel_ty, sub_name)
                    && !self.is_switch_type_covered(
                        &sub_inst_ty,
                        sw,
                        unguarded_keys,
                        1,
                        &mut covered,
                    )
                {
                    let type_disp =
                        self.format_switch_subtype_name(sub_name.as_str(), &sub_inst_ty);
                    let binding = if use_unnamed {
                        "_".to_string()
                    } else {
                        format!("v{}", missing.len())
                    };
                    missing.push(format!("{type_disp} {binding}"));
                }
            }
        }
        missing
    }

    fn format_switch_subtype_name(&self, internal: &str, inst_ty: &Type) -> String {
        let cur_pkg = self
            .table
            .import_scopes
            .get(&self.file_id)
            .map_or("", |s| s.package.as_str());
        let sc = self.table.import_scopes.get(&self.file_id);
        let base = if let Some((pkg, rest)) = internal.rsplit_once('/') {
            let dotted_rest = rest.replace('$', ".");
            let simple = rest.rsplit('$').next().unwrap_or(rest);
            let same_enclosing = internal
                .rsplit_once('$')
                .is_some_and(|(enc, _)| enc == self.current_class);
            let single_imported = sc
                .and_then(|s| s.single_types.get(simple))
                .is_some_and(|target| target == internal);
            let top_name = rest.split('$').next().unwrap_or(rest);
            let top_imported = sc
                .and_then(|s| s.single_types.get(top_name))
                .is_some_and(|target| *target == format!("{pkg}/{top_name}"));
            if same_enclosing || single_imported {
                simple.to_string()
            } else if pkg == cur_pkg || top_imported || pkg == "java/lang" {
                dotted_rest
            } else {
                format!("{}.{dotted_rest}", pkg.replace('/', "."))
            }
        } else {
            let simple = internal.rsplit('$').next().unwrap_or(internal);
            let same_enclosing = internal
                .rsplit_once('$')
                .is_some_and(|(enc, _)| enc == self.current_class);
            if same_enclosing {
                simple.to_string()
            } else {
                internal.replace('$', ".")
            }
        };
        if let Type::Class(ct) = inst_ty
            && !ct.args.is_empty()
        {
            let wildcards = vec!["?"; ct.args.len()].join(", ");
            format!("{base}<{wildcards}>")
        } else {
            base
        }
    }

    fn infer_candidate_for_diagnostic(
        &self,
        cand: &CandidateMethod,
        explicit_targs: &[Type],
        arg_count: usize,
        checked_arg_types: &[Type],
        sig: &str,
    ) -> Result<AHashMap<Symbol, Type>, String> {
        let is_varargs = cand.symbol.is_varargs();
        let n_params = cand.subst_params.len();
        let mut inferred_subst: AHashMap<Symbol, Type> = AHashMap::new();
        if !cand.symbol.type_params.is_empty() {
            let m_tp_names: smallvec::SmallVec<Symbol, 4> =
                cand.symbol.type_params.iter().map(|tp| tp.name).collect();
            let mut ictx = InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
                (
                    tp.name,
                    tp.upper_bound().tag_type_vars_scoped(
                        &m_tp_names,
                        Some(METHOD_TYPE_VAR_TAG),
                        METHOD_TYPE_VAR_TAG,
                    ),
                )
            }))
            .with_owner_filter(METHOD_TYPE_VAR_TAG);
            for (i, arg_ty) in checked_arg_types.iter().enumerate() {
                if arg_ty.is_error() {
                    continue;
                }
                let formal = if is_varargs && i >= n_params.saturating_sub(1) {
                    cand.subst_params.last().map(|p| {
                        if arg_count == n_params && self.assignment_conversion(p, arg_ty) {
                            p
                        } else if let Type::Array(elem) = p {
                            elem.as_ref()
                        } else {
                            p
                        }
                    })
                } else {
                    cand.subst_params.get(i)
                };
                if let Some(f) = formal {
                    ictx.constrain_subtype(self.table, arg_ty, f);
                }
            }
            ictx.incorporate_bounds(self.table);
            inferred_subst = ictx.resolve(self.table);
            for (tp, explicit) in cand.symbol.type_params.iter().zip(explicit_targs.iter()) {
                inferred_subst.insert(tp.name, explicit.clone());
            }
            // Check inferred upper-bound violations first!
            for tp in &cand.symbol.type_params {
                if let Some(inferred) = inferred_subst.get(&tp.name)
                    && !inferred.is_error()
                {
                    for bound in &tp.bounds {
                        let eff_bound =
                            bound.substitute_for_owner(&inferred_subst, METHOD_TYPE_VAR_TAG);
                        if !eff_bound.is_object()
                            && !eff_bound.is_error()
                            && !is_subtype(self.table, inferred, &eff_bound)
                        {
                            return Err(format!(
                                "candidate `{sig}` is not applicable: inferred type `{inferred}` for type parameter `{}` does not conform to upper bound `{eff_bound}`",
                                tp.name
                            ));
                        }
                    }
                }
            }
        }
        Ok(inferred_subst)
    }

    fn explain_overload_candidate(
        &self,
        cand: &CandidateMethod,
        explicit_targs: &[Type],
        args: &[ExprId],
        checked_arg_types: &[Type],
    ) -> (String, Option<(Span, String)>) {
        let sig = format_candidate_sig(cand);
        if !cand.symbol.type_params.is_empty()
            && !explicit_targs.is_empty()
            && explicit_targs.len() != cand.symbol.type_params.len()
        {
            return (
                format!(
                    "candidate `{sig}` is not applicable: explicit type argument count mismatch (expected {}, found {})",
                    cand.symbol.type_params.len(),
                    explicit_targs.len()
                ),
                None,
            );
        }
        let is_varargs = cand.symbol.is_varargs();
        let n_params = cand.subst_params.len();
        if is_varargs {
            let fixed = n_params.saturating_sub(1);
            if args.len() < fixed {
                return (
                    format!(
                        "candidate `{sig}` is not applicable: too few arguments (expected at least {fixed}, found {})",
                        args.len()
                    ),
                    None,
                );
            }
        } else if args.len() != n_params {
            return (
                format!(
                    "candidate `{sig}` is not applicable: actual and formal argument lists differ in length (expected {n_params}, found {})",
                    args.len()
                ),
                None,
            );
        }

        let inferred_subst = match self.infer_candidate_for_diagnostic(
            cand,
            explicit_targs,
            args.len(),
            checked_arg_types,
            &sig,
        ) {
            Ok(subst) => subst,
            Err(message) => return (message, None),
        };

        // Find the first argument whose type cannot convert to the expected formal parameter.
        for (i, arg_ty) in checked_arg_types.iter().enumerate() {
            if arg_ty.is_error() {
                continue;
            }
            let formal = if is_varargs && i >= n_params.saturating_sub(1) {
                let Some(last_p) = cand.subst_params.last() else {
                    break;
                };
                let last_sub = if inferred_subst.is_empty() {
                    last_p.clone()
                } else {
                    last_p.substitute_for_owner(&inferred_subst, METHOD_TYPE_VAR_TAG)
                };
                if args.len() == n_params && self.assignment_conversion(&last_sub, arg_ty) {
                    continue;
                }
                if let Type::Array(elem) = &last_sub {
                    (**elem).clone()
                } else {
                    last_sub
                }
            } else {
                let Some(p) = cand.subst_params.get(i) else {
                    break;
                };
                if inferred_subst.is_empty() {
                    p.clone()
                } else {
                    p.substitute_for_owner(&inferred_subst, METHOD_TYPE_VAR_TAG)
                }
            };
            if !self.assignment_conversion(&formal, arg_ty) {
                let arg_span = args
                    .get(i)
                    .map_or(Span::SYNTHETIC, |&eid| self.arena.expr_span(eid));
                return (
                    format!(
                        "candidate `{sig}` is not applicable: argument #{} mismatch (`{arg_ty}` cannot be converted to `{formal}`)",
                        i + 1
                    ),
                    Some((arg_span, format!("expected `{formal}`, found `{arg_ty}`"))),
                );
            }
        }
        (
            format!(
                "candidate `{sig}` is not applicable for arguments ({})",
                format_type_list(checked_arg_types)
            ),
            None,
        )
    }
}

fn format_type_list(types: &[Type]) -> String {
    types
        .iter()
        .map(|t| {
            if t.is_error() {
                "<error>".to_string()
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_candidate_sig(c: &CandidateMethod) -> String {
    let last_idx = c.subst_params.len().saturating_sub(1);
    let is_varargs = c.symbol.is_varargs();
    let params = c
        .subst_params
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            if is_varargs
                && idx == last_idx
                && let Type::Array(elem) = p
            {
                format!("{elem}...")
            } else {
                p.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let display_name = if c.symbol.is_constructor() {
        c.symbol
            .owner
            .rsplit(['/', '$'])
            .next()
            .unwrap_or(c.symbol.name.as_str())
    } else {
        c.symbol.name.as_str()
    };
    format!("{display_name}({params})")
}

fn primitive_arg_help(ty: &Type) -> String {
    let ty_str = ty.to_string();
    if let Some(wrapper) = boxed_wrapper_suggestion(&ty_str) {
        format!("Java generics only accept reference types; use `{wrapper}` instead of `{ty_str}`")
    } else {
        "Java generics only accept reference types; replace with a reference type such as `Void` or `Object`"
            .to_string()
    }
}

fn incompatible_types_help(target: &Type, source: &Type, allow_cast_hint: bool) -> String {
    if *source == Type::Void {
        return "a `void` expression does not produce a value".to_string();
    }
    if *target == Type::Void {
        return "a `void` method cannot return a value; remove the expression after `return`"
            .to_string();
    }
    let target_str = target.to_string();
    if source.is_string()
        && let Some(parse_hint) = parse_string_hint(&target_str)
    {
        return parse_hint.to_string();
    }
    if target.is_string() && *source != Type::Null {
        return "convert the value to a `String` with `String.valueOf(...)` or `.toString()`"
            .to_string();
    }
    if *source == Type::Null
        && matches!(target, Type::Primitive(_))
        && let Some(wrapper) = boxed_wrapper_suggestion(&target_str)
    {
        return format!(
            "primitive type `{target_str}` cannot hold `null`; use boxed type `{wrapper}` or a default value"
        );
    }
    if allow_cast_hint
        && matches!(target, Type::Primitive(_))
        && target.is_numeric()
        && source
            .unboxed()
            .is_some_and(|p| Type::Primitive(p).is_numeric())
        || (allow_cast_hint
            && matches!(target, Type::Primitive(_))
            && target.is_numeric()
            && source.is_numeric())
    {
        return format!(
            "converting `{source}` to `{target_str}` may lose precision; cast explicitly if intended: `({target_str}) ...`"
        );
    }
    if *target == Type::Primitive(PrimitiveKind::Boolean) {
        return "Java does not implicitly convert values to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)"
            .to_string();
    }
    if let (Type::Class(t_ct), Type::Class(s_ct)) = (target, source)
        && t_ct.internal_name == s_ct.internal_name
        && (!t_ct.args.is_empty() || !s_ct.args.is_empty())
    {
        return format!(
            "generic type arguments are invariant in Java; `{source}` is not a subtype of `{target_str}` (consider a wildcard such as `? extends ...`)"
        );
    }
    if allow_cast_hint {
        format!(
            "change the expression to produce `{target_str}`, or update the expected type to `{source}`"
        )
    } else {
        format!(
            "`{source}` and `{target_str}` are unrelated types and cannot be cast to one another"
        )
    }
}

fn make_cast_suggestion(
    start_ins: Span,
    end_ins: Span,
    target_disp: &str,
    needs_cast_parens: bool,
) -> Option<Suggestion> {
    if needs_cast_parens {
        Suggestion::multi(
            vec![
                crate::diagnostic::SuggestionEdit::new(start_ins, format!("({target_disp}) (")),
                crate::diagnostic::SuggestionEdit::new(end_ins, ")"),
            ],
            format!("cast expression to `{target_disp}`"),
            Applicability::MaybeIncorrect,
        )
    } else {
        Some(Suggestion::new(
            start_ins,
            format!("({target_disp}) "),
            format!("cast expression to `{target_disp}`"),
            Applicability::MaybeIncorrect,
        ))
    }
}

fn incompatible_types_suggestion(
    table: &SymbolTable,
    target: &Type,
    source: &Type,
    expr_span: Span,
    needs_cast_parens: bool,
) -> Option<Suggestion> {
    if expr_span.file.is_synthetic() || expr_span.range.is_empty() {
        return None;
    }
    let start_ins = Span::new(
        expr_span.file,
        TextRange::new(expr_span.range.start, expr_span.range.start),
    );
    let end_ins = Span::new(
        expr_span.file,
        TextRange::new(expr_span.range.end, expr_span.range.end),
    );
    let target_str = target.to_string();
    if source.is_string() {
        let parser_fn = match target_str.as_str() {
            "int" | "java.lang.Integer" => Some("Integer.parseInt"),
            "long" | "java.lang.Long" => Some("Long.parseLong"),
            "double" | "java.lang.Double" => Some("Double.parseDouble"),
            "float" | "java.lang.Float" => Some("Float.parseFloat"),
            "short" | "java.lang.Short" => Some("Short.parseShort"),
            "byte" | "java.lang.Byte" => Some("Byte.parseByte"),
            "boolean" | "java.lang.Boolean" => Some("Boolean.parseBoolean"),
            _ => None,
        };
        if let Some(call) = parser_fn {
            return Suggestion::multi(
                vec![
                    crate::diagnostic::SuggestionEdit::new(start_ins, format!("{call}(")),
                    crate::diagnostic::SuggestionEdit::new(end_ins, ")"),
                ],
                format!("parse string with `{call}(...)`"),
                Applicability::MaybeIncorrect,
            );
        }
    }
    if target.is_string() && *source != Type::Null && *source != Type::Void {
        return Suggestion::multi(
            vec![
                crate::diagnostic::SuggestionEdit::new(start_ins, "String.valueOf("),
                crate::diagnostic::SuggestionEdit::new(end_ins, ")"),
            ],
            "convert to `String` with `String.valueOf(...)`",
            Applicability::MaybeIncorrect,
        );
    }
    if matches!(target, Type::Primitive(_))
        && target.is_numeric()
        && (source.is_numeric()
            || source
                .unboxed()
                .is_some_and(|p| Type::Primitive(p).is_numeric()))
    {
        return make_cast_suggestion(start_ins, end_ins, &target_str, needs_cast_parens);
    }
    if target.is_reference()
        && source.is_reference()
        && *source != Type::Null
        && is_castable(table, target, source)
    {
        let short_target = short_type_display(target);
        if short_target.contains("capture#")
            || short_target.contains("<error>")
            || short_target.contains("<null>")
            || short_target.contains(" & ")
        {
            return None;
        }
        return make_cast_suggestion(start_ins, end_ins, &short_target, needs_cast_parens);
    }
    None
}

fn short_type_display(ty: &Type) -> String {
    let s = ty.to_string();
    if let Some(rest) = s.strip_prefix("java.lang.")
        && !rest.contains('.')
    {
        return rest.to_string();
    }
    s
}

fn type_ref_array_depth(mut ty: &TypeRef) -> usize {
    let mut depth = 0;
    while let TypeRef::Array { element, .. } = ty {
        depth += 1;
        ty = element;
    }
    depth
}

fn is_narrowing_primitive_for_boxing(source: &Type, target: PrimitiveKind) -> bool {
    matches!(
        (source, target),
        (
            Type::Primitive(PrimitiveKind::Int),
            PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char
        ) | (
            Type::Primitive(PrimitiveKind::Short),
            PrimitiveKind::Byte | PrimitiveKind::Char
        ) | (
            Type::Primitive(PrimitiveKind::Char),
            PrimitiveKind::Byte | PrimitiveKind::Short
        )
    )
}

fn class_type_has_top_level_wildcard(ct: &ClassType) -> bool {
    ct.args
        .iter()
        .any(|a| matches!(a, TypeArg::Wildcard { .. }))
        || ct
            .owner
            .as_deref()
            .is_some_and(class_type_has_top_level_wildcard)
}

fn block_has_void_return(arena: &AstArena, block: &Block) -> bool {
    arena
        .stmt_list(block.stmts)
        .iter()
        .any(|&s| stmt_has_void_return(arena, s))
}

fn stmt_has_void_return(arena: &AstArena, stmt_id: StmtId) -> bool {
    match arena.stmt(stmt_id) {
        Stmt::Return { value: None, .. } => true,
        Stmt::Block(b) => block_has_void_return(arena, b),
        Stmt::Synchronized(s) => block_has_void_return(arena, &s.body),
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            stmt_has_void_return(arena, *then_branch)
                || else_branch.is_some_and(|e| stmt_has_void_return(arena, e))
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { stmt: body, .. } => stmt_has_void_return(arena, *body),
        Stmt::For(f) => stmt_has_void_return(arena, f.body),
        Stmt::EnhancedFor(ef) => stmt_has_void_return(arena, ef.body),
        Stmt::Try(t) => {
            block_has_void_return(arena, &t.body)
                || t.catches
                    .iter()
                    .any(|c| block_has_void_return(arena, &c.body))
                || t.finally
                    .as_ref()
                    .is_some_and(|f| block_has_void_return(arena, f))
        }
        Stmt::Switch(sw) => sw.arms.iter().any(|arm| match &arm.body {
            SwitchArmBody::Block(b) => block_has_void_return(arena, b),
            SwitchArmBody::Stmts(ss) => arena
                .stmt_list(*ss)
                .iter()
                .any(|&s| stmt_has_void_return(arena, s)),
            _ => false,
        }),
        _ => false,
    }
}

fn block_has_value_return(arena: &AstArena, block: &Block) -> bool {
    arena
        .stmt_list(block.stmts)
        .iter()
        .any(|&s| stmt_has_value_return(arena, s))
}

fn stmt_has_value_return(arena: &AstArena, stmt_id: StmtId) -> bool {
    match arena.stmt(stmt_id) {
        Stmt::Return { value: Some(_), .. } => true,
        Stmt::Block(b) => block_has_value_return(arena, b),
        Stmt::Synchronized(s) => block_has_value_return(arena, &s.body),
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            stmt_has_value_return(arena, *then_branch)
                || else_branch.is_some_and(|e| stmt_has_value_return(arena, e))
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { stmt: body, .. } => stmt_has_value_return(arena, *body),
        Stmt::For(f) => stmt_has_value_return(arena, f.body),
        Stmt::EnhancedFor(ef) => stmt_has_value_return(arena, ef.body),
        Stmt::Try(t) => {
            block_has_value_return(arena, &t.body)
                || t.catches
                    .iter()
                    .any(|c| block_has_value_return(arena, &c.body))
                || t.finally
                    .as_ref()
                    .is_some_and(|f| block_has_value_return(arena, f))
        }
        Stmt::Switch(sw) => sw.arms.iter().any(|arm| match &arm.body {
            SwitchArmBody::Block(b) => block_has_value_return(arena, b),
            SwitchArmBody::Stmts(ss) => arena
                .stmt_list(*ss)
                .iter()
                .any(|&s| stmt_has_value_return(arena, s)),
            _ => false,
        }),
        _ => false,
    }
}

fn is_poly_invocation_arg(arena: &AstArena, expr_id: ExprId) -> bool {
    match &arena.expr(expr_id).kind {
        ExprKind::MethodCall(id) => arena.method_call(*id).type_args.is_empty(),
        ExprKind::Conditional {
            then_expr,
            else_expr,
            ..
        } => is_poly_invocation_arg(arena, *then_expr) || is_poly_invocation_arg(arena, *else_expr),
        ExprKind::Paren(inner) => is_poly_invocation_arg(arena, *inner),
        _ => false,
    }
}

fn is_erased_compatible(table: &SymbolTable, actual: &Type, formal: &Type) -> bool {
    if actual.is_object() || formal.is_object() {
        return true;
    }
    is_assignable(table, &formal.erasure(), &actual.erasure())
}

#[expect(
    clippy::too_many_lines,
    reason = "Matches method reference candidate with generic inference and varargs handling"
)]
fn match_method_ref_candidate(
    table: &SymbolTable,
    cand: &CandidateMethod,
    explicit_targs: &[Type],
    actuals: &[Type],
    sam_return: &Type,
    strict: bool,
    allow_varargs: bool,
) -> Option<(Vec<Type>, Type, Vec<Type>)> {
    // The SAM supplies the symbolic call-site signature, including primitive
    // coordinates. For an unbound reference, actuals already excludes the receiver.
    if cand.symbol.is_polymorphic_signature && explicit_targs.is_empty() {
        let ret = if cand.symbol.return_type.is_object() {
            sam_return.erasure()
        } else {
            cand.symbol.return_type.clone()
        };
        return Some((
            actuals.iter().map(Type::erasure).collect(),
            ret,
            cand.subst_throws.clone(),
        ));
    }
    if allow_varargs {
        if !cand.symbol.is_varargs() || actuals.len() + 1 < cand.subst_params.len() {
            return None;
        }
    } else if cand.subst_params.len() != actuals.len() {
        return None;
    }

    if !cand.symbol.type_params.is_empty()
        && !explicit_targs.is_empty()
        && cand.symbol.type_params.len() != explicit_targs.len()
    {
        return None;
    }

    let captured_actuals: Option<Vec<Type>> = (!cand.symbol.type_params.is_empty()
        && explicit_targs.is_empty()
        && actuals.iter().any(|t| {
            matches!(
                t,
                Type::Class(ct)
                    if !ct.is_raw && ct.args.iter().any(|a| matches!(a, TypeArg::Wildcard { .. }))
            )
        }))
    .then(|| {
        actuals
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let fp = if allow_varargs && i + 1 >= cand.subst_params.len() {
                    cand.subst_params.last().map(|last| match last {
                        Type::Array(e) => e.as_ref(),
                        other => other,
                    })
                } else {
                    cand.subst_params.get(i)
                };
                fp.map_or_else(|| t.clone(), |f| capture_args_for_formal(table, t, f))
            })
            .collect()
    });
    let eff_actuals = captured_actuals.as_deref().unwrap_or(actuals);

    let (inst_params, inst_ret, inst_throws) = if cand.symbol.type_params.is_empty() {
        (
            cand.subst_params.clone(),
            cand.subst_return.clone(),
            cand.subst_throws.clone(),
        )
    } else if !explicit_targs.is_empty() {
        let mut solved = AHashMap::with_capacity(explicit_targs.len());
        for (tp, arg) in cand.symbol.type_params.iter().zip(explicit_targs.iter()) {
            solved.insert(tp.name, arg.clone());
        }
        if !method_ref_bounds_satisfied(table, cand, &solved) {
            return None;
        }
        (
            cand.subst_params
                .iter()
                .map(|p| p.substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG))
                .collect(),
            cand.subst_return
                .substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG),
            cand.subst_throws
                .iter()
                .map(|t| t.substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG))
                .collect(),
        )
    } else {
        let m_tp_names: smallvec::SmallVec<Symbol, 4> =
            cand.symbol.type_params.iter().map(|tp| tp.name).collect();
        let mut ctx = InferenceContext::new(cand.symbol.type_params.iter().map(|tp| {
            (
                tp.name,
                tp.upper_bound().tag_type_vars_scoped(
                    &m_tp_names,
                    Some(METHOD_TYPE_VAR_TAG),
                    METHOD_TYPE_VAR_TAG,
                ),
            )
        }))
        .with_owner_filter(METHOD_TYPE_VAR_TAG);
        for (i, actual) in eff_actuals.iter().enumerate() {
            let formal = if allow_varargs && i + 1 >= cand.subst_params.len() {
                match cand.subst_params.last() {
                    Some(Type::Array(e)) => e.as_ref(),
                    Some(other) => other,
                    None => continue,
                }
            } else if let Some(fp) = cand.subst_params.get(i) {
                fp
            } else {
                continue;
            };
            ctx.constrain_subtype(table, actual, formal);
        }
        if *sam_return != Type::Void {
            ctx.constrain_return(table, &cand.subst_return, sam_return);
        }
        ctx.incorporate_bounds(table);
        let solved = ctx.resolve(table);
        let inst_throws = if cand.subst_throws.is_empty() {
            Vec::new()
        } else {
            let mut throws_subst = solved.clone();
            let runtime_ex = Type::class("java/lang/RuntimeException");
            for tp in &cand.symbol.type_params {
                if !ctx.is_constrained(tp.name)
                    && cand
                        .subst_throws
                        .iter()
                        .any(|t| type_mentions_var(t, tp.name))
                    && is_subtype(table, &runtime_ex, &tp.upper_bound())
                {
                    throws_subst.insert(tp.name, runtime_ex.clone());
                }
            }
            cand.subst_throws
                .iter()
                .map(|t| t.substitute_for_owner(&throws_subst, METHOD_TYPE_VAR_TAG))
                .collect()
        };
        if !method_ref_bounds_satisfied(table, cand, &solved) {
            return None;
        }
        (
            cand.subst_params
                .iter()
                .map(|p| p.substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG))
                .collect(),
            cand.subst_return
                .substitute_for_owner(&solved, METHOD_TYPE_VAR_TAG),
            inst_throws,
        )
    };

    if allow_varargs {
        let fixed = inst_params.len().saturating_sub(1);
        let var_elem = match inst_params.last() {
            Some(Type::Array(e)) => e.as_ref(),
            Some(other) => other,
            None => return None,
        };
        for (i, actual) in eff_actuals.iter().enumerate() {
            let formal = if i < fixed {
                inst_params.get(i)?
            } else {
                var_elem
            };
            if !is_assignable(table, formal, actual) {
                return None;
            }
        }
        Some((inst_params, inst_ret, inst_throws))
    } else if strict {
        eff_actuals
            .iter()
            .zip(inst_params.iter())
            .all(|(a, f)| is_subtype_unchecked(table, a, f))
            .then_some((inst_params, inst_ret, inst_throws))
    } else if params_compatible(table, eff_actuals, &inst_params) {
        Some((inst_params, inst_ret, inst_throws))
    } else {
        None
    }
}

// Validate all bounds after substitution, including recursive bounds
// such as Comparable<T> and secondary bounds of an intersection.
fn method_ref_bounds_satisfied(
    table: &SymbolTable,
    cand: &CandidateMethod,
    solved: &AHashMap<Symbol, Type>,
) -> bool {
    let names: smallvec::SmallVec<Symbol, 4> =
        cand.symbol.type_params.iter().map(|tp| tp.name).collect();
    cand.symbol.type_params.iter().all(|tp| {
        let Some(actual) = solved.get(&tp.name) else {
            return true;
        };
        tp.bounds.iter().all(|bound| {
            let bound = bound
                .tag_type_vars_scoped(&names, Some(METHOD_TYPE_VAR_TAG), METHOD_TYPE_VAR_TAG)
                .substitute_for_owner(solved, METHOD_TYPE_VAR_TAG);
            bound.is_object()
                || bound.is_error()
                || actual.is_error()
                || is_subtype_unchecked(table, &actual.boxed(), &bound)
        })
    })
}

fn is_cast_poly_expr(arena: &AstArena, expr_id: ExprId) -> bool {
    match &arena.expr(expr_id).kind {
        ExprKind::Lambda(_) | ExprKind::MethodRef(_) => true,
        ExprKind::Paren(inner) => is_cast_poly_expr(arena, *inner),
        ExprKind::Conditional {
            then_expr,
            else_expr,
            ..
        } => is_cast_poly_expr(arena, *then_expr) || is_cast_poly_expr(arena, *else_expr),
        ExprKind::Switch(sw) => sw.arms.iter().any(|a| match &a.body {
            SwitchArmBody::Expr(e) => is_cast_poly_expr(arena, *e),
            _ => false,
        }),
        _ => false,
    }
}

fn canonicalize_method_tp_map(cand: &CandidateMethod) -> AHashMap<Symbol, Type> {
    cand.symbol
        .type_params
        .iter()
        .enumerate()
        .map(|(i, tp)| {
            let canonical = Symbol::intern(&format!("#mtp{i}"));
            (
                tp.name,
                Type::TypeVar(crate::types::TypeVar {
                    name: canonical,
                    owner: METHOD_TYPE_VAR_TAG,
                    upper_bound: Arc::new(tp.upper_bound()),
                    lower_bound: None,
                    capture_id: 0,
                }),
            )
        })
        .collect()
}

fn abstract_params_override_equivalent(a: &CandidateMethod, b: &CandidateMethod) -> bool {
    if a.subst_params.len() != b.subst_params.len() {
        return false;
    }
    if a.symbol.type_params.is_empty() && b.symbol.type_params.is_empty() {
        return a.subst_params == b.subst_params;
    }
    if a.symbol.type_params.len() != b.symbol.type_params.len() {
        return false;
    }
    let map_a = canonicalize_method_tp_map(a);
    let map_b = canonicalize_method_tp_map(b);
    a.subst_params
        .iter()
        .zip(b.subst_params.iter())
        .all(|(pa, pb)| {
            pa.substitute_for_owner(&map_a, METHOD_TYPE_VAR_TAG)
                == pb.substitute_for_owner(&map_b, METHOD_TYPE_VAR_TAG)
        })
}

/// Collect overloads from every bound. Override-equivalent abstract methods
/// contribute one invocation type, including their common checked exceptions.
fn methods_across_bounds(
    table: &SymbolTable,
    owners: &[ClassType],
    name: &str,
) -> Vec<CandidateMethod> {
    methods_across_bounds_filtered(table, owners, name, |_, _| true)
}

fn methods_across_bounds_filtered(
    table: &SymbolTable,
    owners: &[ClassType],
    name: &str,
    mut allow: impl FnMut(&ClassType, &CandidateMethod) -> bool,
) -> Vec<CandidateMethod> {
    let Some((first, rest)) = owners.split_first() else {
        return Vec::new();
    };
    let mut methods: Vec<CandidateMethod> = table
        .collect_methods(first, name)
        .into_iter()
        .filter(|c| allow(first, c))
        .collect();
    for owner in rest {
        for mut candidate in table.collect_methods(owner, name) {
            if !allow(owner, &candidate) {
                continue;
            }
            // Same method declaration reached through multiple bounds (e.g., `Object` or a
            // common supertype, or a diamond anonymous class alongside its parameterized super).
            if let Some(existing) = methods.iter_mut().find(|other| {
                other.symbol.owner == candidate.symbol.owner
                    && other.symbol.descriptor == candidate.symbol.descriptor
            }) {
                if candidate.subst_return != existing.subst_return
                    && is_subtype(table, &candidate.subst_return, &existing.subst_return)
                {
                    *existing = candidate;
                }
                continue;
            }
            if !candidate.symbol.is_static()
                && !candidate.symbol.is_private()
                && let Some(existing) = methods.iter_mut().find(|other| {
                    !other.symbol.is_static()
                        && !other.symbol.is_private()
                        && abstract_params_override_equivalent(other, &candidate)
                })
            {
                if candidate.symbol.is_abstract() && existing.symbol.is_abstract() {
                    let throws = super::env::intersect_throws(
                        table,
                        &existing.subst_throws,
                        &candidate.subst_throws,
                    );
                    let cand_ret = if candidate.symbol.type_params.is_empty() {
                        candidate.subst_return.clone()
                    } else {
                        candidate.subst_return.substitute_for_owner(
                            &canonicalize_method_tp_map(&candidate),
                            METHOD_TYPE_VAR_TAG,
                        )
                    };
                    let exist_ret = if existing.symbol.type_params.is_empty() {
                        existing.subst_return.clone()
                    } else {
                        existing.subst_return.substitute_for_owner(
                            &canonicalize_method_tp_map(existing),
                            METHOD_TYPE_VAR_TAG,
                        )
                    };
                    if cand_ret != exist_ret && is_subtype(table, &cand_ret, &exist_ret) {
                        candidate.subst_throws = throws;
                        *existing = candidate;
                    } else {
                        existing.subst_throws = throws;
                    }
                    continue;
                }
                let cand_overrides = (existing.symbol.is_abstract()
                    && !candidate.symbol.is_abstract())
                    || (!candidate.symbol.is_abstract()
                        && !existing.symbol.is_abstract()
                        && (is_erased_subtype(
                            table,
                            candidate.symbol.owner,
                            existing.symbol.owner,
                        ) || (existing.owner_is_interface && !candidate.owner_is_interface)
                            || table
                                .get_class_sym(candidate.symbol.owner)
                                .is_some_and(|c| {
                                    c.is_diamond_anon && c.internal_name == owner.internal_name
                                })));
                if cand_overrides {
                    *existing = candidate;
                    continue;
                }
                let exist_overrides = (!existing.symbol.is_abstract()
                    && candidate.symbol.is_abstract())
                    || (!candidate.symbol.is_abstract()
                        && !existing.symbol.is_abstract()
                        && (is_erased_subtype(
                            table,
                            existing.symbol.owner,
                            candidate.symbol.owner,
                        ) || (!existing.owner_is_interface && candidate.owner_is_interface)));
                if exist_overrides {
                    continue;
                }
            }
            methods.push(candidate);
        }
    }
    methods
}

/// Keep applicability, exact reference inference and final selection in sync
/// for methods whose invocation type depends on the receiver.
fn reference_candidates(table: &SymbolTable, receiver: &Type, name: &str) -> Vec<CandidateMethod> {
    let owners = type_to_class_types_in_table(table, receiver);
    let mut methods = methods_across_bounds(table, &owners, name);
    for method in &mut methods {
        if !method.subst_params.is_empty() {
            continue;
        }
        if name == "clone" && matches!(receiver, Type::Array(_)) {
            method.subst_return = receiver.clone();
            method.subst_throws.clear();
        } else if name == "getClass" && !method.symbol.is_static() {
            method.subst_return = Type::Class(ClassType::parameterized(
                Symbol::CLASS,
                vec![TypeArg::Wildcard {
                    upper: Some(Arc::new(receiver.erasure())),
                    lower: None,
                }],
            ));
        }
    }
    methods
}

fn type_to_class_type_in_table(table: &SymbolTable, ty: &Type) -> Option<ClassType> {
    match ty {
        Type::TypeVar(tv) if tv.upper_bound.is_object() && !tv.owner.is_empty() => {
            if let Some(cls) = table.get_class(&tv.owner)
                && let Some(tp) = cls.type_params.iter().find(|p| p.name == tv.name)
            {
                let bound = tp.upper_bound();
                if !bound.is_object() {
                    return type_to_class_type(&bound);
                }
            }
            type_to_class_type(ty)
        }
        _ => type_to_class_type(ty),
    }
}

fn type_to_class_types_in_table(table: &SymbolTable, ty: &Type) -> Vec<ClassType> {
    let mut out = Vec::new();
    collect_class_types_in_table(table, ty, &mut out);
    out
}

fn collect_class_types_in_table(table: &SymbolTable, ty: &Type, out: &mut Vec<ClassType>) {
    match ty {
        Type::TypeVar(tv) if tv.upper_bound.is_object() && !tv.owner.is_empty() => {
            if let Some(cls) = table.get_class(&tv.owner)
                && let Some(tp) = cls.type_params.iter().find(|p| p.name == tv.name)
            {
                let bound = tp.upper_bound();
                if !bound.is_object() {
                    collect_class_types(&bound, out);
                    return;
                }
            }
            collect_class_types(ty, out);
        }
        Type::Intersection(bounds) => {
            for b in bounds.iter() {
                collect_class_types_in_table(table, b, out);
            }
        }
        _ => collect_class_types(ty, out),
    }
}

fn strip_parens(arena: &AstArena, mut expr_id: ExprId) -> ExprId {
    while let ExprKind::Paren(inner) = &arena.expr(expr_id).kind {
        expr_id = *inner;
    }
    expr_id
}

fn annotation_target_allowed(targets: &[String], site: &str) -> bool {
    if targets.iter().any(|t| t == site) {
        return true;
    }
    match site {
        "void method" => targets.iter().any(|t| t == "METHOD"),
        "var local" => targets.iter().any(|t| t == "LOCAL_VARIABLE"),
        "var parameter" => targets.iter().any(|t| t == "PARAMETER"),
        "ANNOTATION_TYPE" => targets.iter().any(|t| t == "TYPE" || t == "TYPE_USE"),
        "RECORD_COMPONENT" => targets
            .iter()
            .any(|t| matches!(t.as_str(), "FIELD" | "METHOD" | "PARAMETER" | "TYPE_USE")),
        "FIELD" | "METHOD" | "PARAMETER" | "LOCAL_VARIABLE" | "CONSTRUCTOR" | "TYPE"
        | "TYPE_PARAMETER" => targets.iter().any(|t| t == "TYPE_USE"),
        _ => false,
    }
}

fn capture_args_for_formal(table: &SymbolTable, actual: &Type, orig_formal: &Type) -> Type {
    let (Type::Class(ac), Type::Class(ofc)) = (actual, orig_formal) else {
        return actual.clone();
    };
    if ac.is_raw
        || ofc.is_raw
        || ofc.args.is_empty()
        || !ac
            .args
            .iter()
            .any(|a| matches!(a, TypeArg::Wildcard { .. }))
    {
        return actual.clone();
    }
    // Projection captures wildcards in the subtype. Capture once so inference
    // and applicability see the same variable for e.g. List<?> as Collection<? extends E>.
    if ac.internal_name != ofc.internal_name {
        return if type_has_owner_var(orig_formal, METHOD_TYPE_VAR_TAG)
            && is_erased_subtype(table, ac.internal_name, ofc.internal_name)
        {
            Type::Class(capture_conversion(table, ac))
        } else {
            actual.clone()
        };
    }
    if ac.args.len() != ofc.args.len() {
        return actual.clone();
    }
    let needs_capture = |arg: &TypeArg, formal: &TypeArg| {
        matches!(arg, TypeArg::Wildcard { .. })
            && matches!(formal, TypeArg::Exact(Type::TypeVar(tv)) if tv.owner == METHOD_TYPE_VAR_TAG)
    };
    let pairs = ac.args.iter().zip(ofc.args.iter());
    if !pairs.clone().any(|(a, f)| needs_capture(a, f)) {
        return actual.clone();
    }
    let captured = capture_conversion(table, ac);
    let args = pairs
        .zip(&captured.args)
        .map(|((a, f), cap)| {
            if needs_capture(a, f) {
                cap.clone()
            } else {
                a.clone()
            }
        })
        .collect();
    Type::Class(ClassType { args, ..ac.clone() })
}

fn substitute_unconstrained_to_wildcards(
    ty: &Type,
    solved: &AHashMap<Symbol, Type>,
    unconstrained: &AHashSet<Symbol>,
) -> Type {
    match ty {
        Type::Class(ct) => Type::Class(ClassType {
            internal_name: ct.internal_name,
            args: ct
                .args
                .iter()
                .map(|arg| match arg {
                    TypeArg::Exact(Type::TypeVar(tv))
                        if tv.owner == METHOD_TYPE_VAR_TAG && unconstrained.contains(&tv.name) =>
                    {
                        match solved.get(&tv.name) {
                            Some(ub) if !ub.is_object() && !ub.is_error() => TypeArg::Wildcard {
                                upper: Some(Arc::new(ub.clone())),
                                lower: None,
                            },
                            _ => TypeArg::unbounded(),
                        }
                    }
                    TypeArg::Exact(inner) => TypeArg::Exact(substitute_unconstrained_to_wildcards(
                        inner,
                        solved,
                        unconstrained,
                    )),
                    TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                        upper: upper.as_ref().map(|u| {
                            Arc::new(substitute_unconstrained_to_wildcards(
                                u,
                                solved,
                                unconstrained,
                            ))
                        }),
                        lower: lower.as_ref().map(|l| {
                            Arc::new(substitute_unconstrained_to_wildcards(
                                l,
                                solved,
                                unconstrained,
                            ))
                        }),
                    },
                })
                .collect(),
            is_raw: ct.is_raw,
            owner: ct.owner.as_ref().map(|o| {
                if let Type::Class(oc) = substitute_unconstrained_to_wildcards(
                    &Type::Class((**o).clone()),
                    solved,
                    unconstrained,
                ) {
                    Arc::new(oc)
                } else {
                    Arc::clone(o)
                }
            }),
        }),
        other => other.substitute_for_owner(solved, METHOD_TYPE_VAR_TAG),
    }
}

fn type_contains_tagged_var(ty: &Type, name: Symbol, owner: Symbol) -> bool {
    match ty {
        Type::TypeVar(tv) => tv.name == name && tv.owner == owner,
        Type::Array(elem) => type_contains_tagged_var(elem, name, owner),
        Type::Intersection(bounds) => bounds
            .iter()
            .any(|b| type_contains_tagged_var(b, name, owner)),
        Type::Class(ct) => {
            ct.args.iter().any(|a| match a {
                TypeArg::Exact(t) => type_contains_tagged_var(t, name, owner),
                TypeArg::Wildcard { upper, lower } => {
                    upper
                        .as_deref()
                        .is_some_and(|u| type_contains_tagged_var(u, name, owner))
                        || lower
                            .as_deref()
                            .is_some_and(|l| type_contains_tagged_var(l, name, owner))
                }
            }) || ct
                .owner
                .as_deref()
                .is_some_and(|o| type_contains_tagged_var(&Type::Class(o.clone()), name, owner))
        }
        _ => false,
    }
}

fn call_has_poly_arg(arena: &AstArena, expr_id: ExprId) -> bool {
    match &arena.expr(expr_id).kind {
        ExprKind::MethodCall(id) => arena
            .expr_list(arena.method_call(*id).args)
            .iter()
            .any(|&a| is_poly_expr(arena, a) || call_has_poly_arg(arena, a)),
        ExprKind::Paren(inner) => call_has_poly_arg(arena, *inner),
        _ => false,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Wildcard capture check needs full parameter list and sibling argument types"
)]
fn wildcard_capture_compatible(
    table: &SymbolTable,
    actual: &Type,
    orig_formal: &Type,
    inst_formal: &Type,
    method_type_params: &[crate::sema::env::TypeParamSymbol],
    all_orig_params: &[Type],
    param_idx: usize,
    initial_arg_types: &[Option<Type>],
) -> bool {
    let (Type::Class(ac), Type::Class(ofc), Type::Class(ifc)) = (actual, orig_formal, inst_formal)
    else {
        return false;
    };
    if !is_erased_subtype(table, ac.internal_name, ifc.internal_name) {
        return false;
    }
    let Some(proj) = project_supertype(table, ac, ifc.internal_name) else {
        return false;
    };
    if proj.args.len() != ofc.args.len() || proj.args.len() != ifc.args.len() {
        return false;
    }
    proj.args
        .iter()
        .zip(ofc.args.iter())
        .zip(ifc.args.iter())
        .all(|((a_arg, o_arg), i_arg)| {
            if crate::types::hierarchy::type_arg_contained_by(table, a_arg, i_arg) {
                return true;
            }
            // JLS §5.1.10 / §18.5.1: if `o_arg` is an exact method type variable `T`, capture
            // conversion binds `T` to a fresh capture variable `CAP` whose lower bound is `lower`
            // (or `Null` if unbounded/upper-bounded). Another argument passed to a sibling
            // parameter mentioning `T` is compatible only if it is a subtype of `CAP`'s lower bound
            // (e.g. `Class<? super T>` accepts `T`, whereas `OpenType<?>` rejects `(Descriptor) null`).
            let cap_bounds: Option<(Option<&Type>, Option<&Type>)> = match a_arg {
                TypeArg::Wildcard { upper, lower } => Some((upper.as_deref(), lower.as_deref())),
                TypeArg::Exact(Type::TypeVar(cap)) if cap.lower_bound.is_some() => Some((
                    Some(cap.upper_bound.as_ref()),
                    cap.lower_bound
                        .as_deref()
                        .filter(|t| !matches!(t, Type::Null)),
                )),
                TypeArg::Exact(_) => None,
            };
            if let Some((upper, lower)) = cap_bounds
                && let TypeArg::Exact(Type::TypeVar(tv)) = o_arg
                && let Some(tp) = method_type_params.iter().find(|tp| tp.name == tv.name)
                && upper.is_none_or(|ua| {
                    let tp_bound = tp.upper_bound();
                    tp_bound.is_object()
                        || tp_bound.contains_type_var()
                        || is_subtype(table, ua, &tp_bound)
                })
                && all_orig_params.iter().enumerate().all(|(idx, p)| {
                    idx == param_idx
                        || !type_mentions_var(p, tv.name)
                        || initial_arg_types
                            .get(idx)
                            .and_then(Option::as_ref)
                            .is_some_and(|t| {
                                matches!(t, Type::Null)
                                    || lower.is_some_and(|lb| is_subtype(table, t, lb))
                            })
                })
            {
                return true;
            }
            false
        })
}

fn is_statement_expression(kind: &ExprKind) -> bool {
    matches!(
        kind,
        ExprKind::Assign { .. }
            | ExprKind::MethodCall(_)
            | ExprKind::NewClass(_)
            | ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec,
                ..
            }
            | ExprKind::Error
    )
}

fn expr_contains_error(arena: &AstArena, expr_id: ExprId) -> bool {
    crate::grow_stack(|| match &arena.expr(expr_id).kind {
        ExprKind::Error => true,
        ExprKind::Ident(id) => id.name == "<error>",
        ExprKind::FieldAccess { receiver, name } => {
            name.name == "<error>" || expr_contains_error(arena, *receiver)
        }
        ExprKind::Paren(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. } => expr_contains_error(arena, *inner),
        ExprKind::Binary { left, right, .. }
        | ExprKind::Assign {
            target: left,
            value: right,
            ..
        }
        | ExprKind::ArrayAccess {
            array: left,
            index: right,
        } => expr_contains_error(arena, *left) || expr_contains_error(arena, *right),
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            expr_contains_error(arena, *cond)
                || expr_contains_error(arena, *then_expr)
                || expr_contains_error(arena, *else_expr)
        }
        ExprKind::MethodCall(call_id) => {
            let call = arena.method_call(*call_id);
            call.name.name == "<error>"
                || call.receiver.is_some_and(|r| expr_contains_error(arena, r))
                || arena
                    .expr_list(call.args)
                    .iter()
                    .any(|&a| expr_contains_error(arena, a))
        }
        ExprKind::InstanceOf(io) => expr_contains_error(arena, io.expr),
        _ => false,
    })
}

fn is_labeled_loop(arena: &AstArena, stmt_id: StmtId) -> bool {
    match arena.stmt(stmt_id) {
        Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For(_) | Stmt::EnhancedFor(_) => true,
        Stmt::Labeled { stmt: inner, .. } => is_labeled_loop(arena, *inner),
        _ => false,
    }
}

fn type_contains_method_tag(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(tv) => {
            tv.owner == METHOD_TYPE_VAR_TAG || type_contains_method_tag(&tv.upper_bound)
        }
        Type::Array(inner) => type_contains_method_tag(inner),
        Type::Class(ct) => ct.args.iter().any(|arg| match arg {
            TypeArg::Exact(t) => type_contains_method_tag(t),
            TypeArg::Wildcard { upper, lower } => {
                upper.as_deref().is_some_and(type_contains_method_tag)
                    || lower.as_deref().is_some_and(type_contains_method_tag)
            }
        }),
        Type::Intersection(bounds) => bounds.iter().any(type_contains_method_tag),
        _ => false,
    }
}

fn is_poly_expr(arena: &AstArena, expr_id: ExprId) -> bool {
    match &arena.expr(expr_id).kind {
        // All switch expressions in invocation contexts are poly expressions.
        ExprKind::Lambda(_) | ExprKind::MethodRef(_) | ExprKind::Switch(_) => true,
        ExprKind::Paren(inner) => is_poly_expr(arena, *inner),
        ExprKind::Conditional {
            then_expr,
            else_expr,
            ..
        } => is_poly_expr(arena, *then_expr) || is_poly_expr(arena, *else_expr),
        ExprKind::NewClass(nc) => matches!(
            &nc.ty,
            TypeRef::Named { segments, .. }
                if segments
                    .last()
                    .is_some_and(|s| s.type_args.as_ref().is_some_and(Vec::is_empty))
        ),
        _ => false,
    }
}

fn type_to_class_type(ty: &Type) -> Option<ClassType> {
    match ty {
        Type::Class(ct) => Some(ct.clone()),
        Type::TypeVar(tv) => type_to_class_type(&tv.upper_bound),
        Type::Intersection(bounds) => bounds.first().and_then(type_to_class_type),
        Type::Array(_) => Some(ClassType::simple_sym(Symbol::OBJECT)),
        _ => None,
    }
}

fn type_to_class_types(ty: &Type) -> Vec<ClassType> {
    let mut out = Vec::new();
    collect_class_types(ty, &mut out);
    out
}

fn collect_class_types(ty: &Type, out: &mut Vec<ClassType>) {
    match ty {
        Type::Class(ct) => out.push(ct.clone()),
        Type::TypeVar(tv) => collect_class_types(&tv.upper_bound, out),
        Type::Intersection(bounds) => {
            for b in bounds.iter() {
                collect_class_types(b, out);
            }
        }
        Type::Array(_) => out.push(ClassType::simple_sym(Symbol::OBJECT)),
        _ => {}
    }
}

fn params_compatible(table: &SymbolTable, actuals: &[Type], formals: &[Type]) -> bool {
    actuals
        .iter()
        .zip(formals.iter())
        .all(|(a, f)| is_assignable(table, f, a))
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum SwitchCaseKey {
    Default,
    Null,
    Int(i32),
    Long(i64),
    Bool(bool),
    FloatBits(u32),
    DoubleBits(u64),
    String(Vec<u16>),
    Enum(Symbol, Symbol),
}

fn switch_key_from_const(cv: &ConstValue) -> SwitchCaseKey {
    match cv {
        ConstValue::Byte(v) => SwitchCaseKey::Int(i32::from(*v)),
        ConstValue::Short(v) => SwitchCaseKey::Int(i32::from(*v)),
        ConstValue::Char(v) => SwitchCaseKey::Int(i32::from(*v)),
        ConstValue::Int(v) => SwitchCaseKey::Int(*v),
        ConstValue::Long(v) => SwitchCaseKey::Long(*v),
        ConstValue::Bool(v) => SwitchCaseKey::Bool(*v),
        ConstValue::Float(v) => SwitchCaseKey::FloatBits(v.to_bits()),
        ConstValue::Double(v) => SwitchCaseKey::DoubleBits(v.to_bits()),
        ConstValue::String(s) => SwitchCaseKey::String(s.clone()),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Implements JLS §15.12.2.5 maximally specific method selection and tie-breaking"
)]
fn select_most_specific(
    table: &SymbolTable,
    matches: &[(&CandidateMethod, Vec<Type>, Type, Option<Type>)],
    is_varargs_phase: bool,
    args: &[ExprId],
    mut functional_more_specific: impl FnMut(ExprId, &Type, &Type) -> bool,
) -> Result<usize, (usize, usize)> {
    if matches.len() == 1 {
        return Ok(0);
    }
    // 1. Deduplicate identical `(owner, name, descriptor)` entries (e.g. from intersection types).
    let mut unique: Vec<usize> = Vec::with_capacity(matches.len());
    for (i, (ci, _, _, _)) in matches.iter().enumerate() {
        let dup = unique.iter().any(|&u| {
            matches.get(u).is_some_and(|(cu, _, _, _)| {
                cu.symbol.owner == ci.symbol.owner
                    && cu.symbol.name == ci.symbol.name
                    && cu.symbol.descriptor == ci.symbol.descriptor
            })
        });
        if !dup {
            unique.push(i);
        }
    }
    if unique.len() <= 1 {
        return Ok(unique.first().copied().unwrap_or(0));
    }

    let expand_params = |idx: usize, k: usize| -> Vec<Type> {
        let Some((_, params, _, va)) = matches.get(idx) else {
            return Vec::new();
        };
        if !is_varargs_phase || va.is_none() || params.is_empty() {
            return params.clone();
        }
        let fixed = params.len().saturating_sub(1);
        let elem = va.clone().unwrap_or_else(Type::object);
        let mut out = Vec::with_capacity(k);
        for p in params.iter().take(fixed.min(k)) {
            out.push(p.clone());
        }
        while out.len() < k {
            out.push(elem.clone());
        }
        out
    };

    let mut at_least_as_specific = |a_idx: usize, b_idx: usize| -> bool {
        let (Some((cand_a, params_a, _, _)), Some((cand_b, params_b, _, _))) =
            (matches.get(a_idx), matches.get(b_idx))
        else {
            return false;
        };
        if !is_varargs_phase && params_a.len() != params_b.len() {
            return false;
        }
        let k = params_a.len().max(params_b.len()).max(args.len());
        // JLS 15.12.2.5: inference for applicability can specialize a generic
        // parameter to the actual argument. Compare the declarations before
        // using those instantiations to disambiguate functional arguments.
        if !cand_a.symbol.type_params.is_empty() || !cand_b.symbol.type_params.is_empty() {
            let more_specific = |a: &CandidateMethod, b: &CandidateMethod| {
                (0..k).all(|i| {
                    let Some(x) = declared_formal(a, i, is_varargs_phase) else {
                        return false;
                    };
                    let Some(y) = declared_formal(b, i, is_varargs_phase) else {
                        return false;
                    };
                    is_decl_param_more_specific_or_eq(table, x, y)
                })
            };
            let a_le_b = more_specific(cand_a, cand_b);
            let b_le_a = more_specific(cand_b, cand_a);
            if a_le_b != b_le_a {
                return a_le_b;
            }
            if !a_le_b {
                // An argument-specific instantiation cannot make incomparable
                // declarations more specific. Functional expressions have their
                // own specificity rules, using the instantiated/unified functional
                // parameter types so distinct method type-var names (`T` vs `U`) match.
                let pa = expand_params(a_idx, k);
                let pb = expand_params(b_idx, k);
                return (0..k).all(|i| {
                    let (Some(a), Some(b)) = (
                        declared_formal(cand_a, i, is_varargs_phase),
                        declared_formal(cand_b, i, is_varargs_phase),
                    ) else {
                        return false;
                    };
                    is_decl_param_more_specific_or_eq(table, a, b)
                        || args.get(i).is_some_and(|&arg| {
                            pa.get(i)
                                .zip(pb.get(i))
                                .is_some_and(|(ia, ib)| functional_more_specific(arg, ia, ib))
                        })
                });
            }
            // Equal declared specificity (`a_le_b && b_le_a`): do not fall through to
            // argument-specialized `pa <: pb` comparison (e.g. `<T> g(T...)` vs `g(Object, Object...)`).
            return true;
        }
        let pa = expand_params(a_idx, k);
        let pb = expand_params(b_idx, k);
        if pa.len() != pb.len() {
            return false;
        }
        let mut more_specific = |(i, (a, b)): (usize, (&Type, &Type))| {
            is_subtype(table, a, b)
                || args
                    .get(i)
                    .is_some_and(|&arg| functional_more_specific(arg, a, b))
        };
        let a_sub_b = pa.iter().zip(&pb).enumerate().all(&mut more_specific);
        let b_sub_a = pb.iter().zip(&pa).enumerate().all(more_specific);
        if a_sub_b && !b_sub_a {
            return true;
        }
        if !a_sub_b {
            return false;
        }
        // Same parameter types: subclass override dominates superclass/superinterface.
        if cand_a.symbol.owner != cand_b.symbol.owner
            && is_erased_subtype(table, cand_a.symbol.owner, cand_b.symbol.owner)
        {
            return true;
        }
        // Equal specificity
        true
    };

    // 2. Compute maximally specific set: indices not strictly dominated by any other candidate.
    let mut max_set: Vec<usize> = Vec::new();
    for &i in &unique {
        let strictly_dominated = unique
            .iter()
            .any(|&j| j != i && at_least_as_specific(j, i) && !at_least_as_specific(i, j));
        if !strictly_dominated {
            max_set.push(i);
        }
    }

    if max_set.len() == 1 {
        return Ok(max_set.first().copied().unwrap_or(0));
    }
    let (Some(&m0), Some(&m1)) = (max_set.first(), max_set.get(1)) else {
        return Ok(unique.first().copied().unwrap_or(0));
    };

    // 3. JLS §15.12.2.5 tie-breaking for override-equivalent maximally specific methods:
    //    - If all share the same erased parameter signature, prefer a unique non-abstract method;
    //    - If all are abstract, pick one whose return type is a subtype of all others' return types.
    let first_erased: Vec<String> = matches.get(m0).map_or_default(|(c, _, _, _)| {
        c.subst_params
            .iter()
            .map(|p| p.erasure().descriptor())
            .collect()
    });
    let all_same_erased_params = max_set.iter().skip(1).all(|&idx| {
        matches.get(idx).is_some_and(|(c, _, _, _)| {
            let ps = &c.subst_params;
            ps.len() == first_erased.len()
                && ps
                    .iter()
                    .zip(first_erased.iter())
                    .all(|(p, e)| p.erasure().descriptor() == *e)
        })
    });
    if all_same_erased_params {
        const ACC_ABSTRACT: u16 = 0x0400;
        let non_abstract: Vec<usize> = max_set
            .iter()
            .copied()
            .filter(|&idx| {
                matches
                    .get(idx)
                    .is_some_and(|(c, _, _, _)| (c.symbol.access_flags & ACC_ABSTRACT) == 0)
            })
            .collect();
        if let [only] = non_abstract.as_slice() {
            return Ok(*only);
        }
        if non_abstract.is_empty() {
            // All abstract: find one whose return type is a subtype of all others' return types.
            if let Some(&winner) = max_set.iter().find(|&&i| {
                matches.get(i).is_some_and(|(_, _, ri, _)| {
                    max_set.iter().all(|&j| {
                        matches
                            .get(j)
                            .is_some_and(|(_, _, rj, _)| is_subtype(table, ri, rj))
                    })
                })
            }) {
                return Ok(winner);
            }
            return Ok(m0);
        }
        // Class method wins over interface default method
        let from_class: Vec<usize> = non_abstract
            .iter()
            .copied()
            .filter(|&idx| {
                matches
                    .get(idx)
                    .is_some_and(|(c, _, _, _)| !c.owner_is_interface)
            })
            .collect();
        if let [only] = from_class.as_slice() {
            return Ok(*only);
        }
    }

    Err((m0, m1))
}

// JLS 15.9.3: build one synthetic generic method for each constructor.
// Rename shadowed class parameters before merging the two inference scopes.
fn diamond_constructor(
    table: &SymbolTable,
    cls: &ClassSymbol,
    self_ty: &Type,
    ctor: &crate::sema::MethodSymbol,
) -> CandidateMethod {
    let mut symbol = ctor.clone();
    let mut params = cls.type_params.clone();
    // The enclosing instance is fixed before inference on the inner class.
    let mut enclosing = Vec::new();
    if let Type::Class(inner) = self_ty {
        let mut owner = inner.owner.as_deref();
        while let Some(outer) = owner {
            enclosing.push((
                outer.internal_name,
                crate::types::hierarchy::build_type_param_subst(table, outer),
            ));
            owner = outer.owner.as_deref();
        }
    }
    let adapt = |ty: &Type| {
        enclosing.iter().fold(ty.clone(), |ty, (owner, map)| {
            ty.substitute_for_owner(map, *owner)
        })
    };
    let mut renamed = AHashMap::new();
    for param in &mut params {
        if ctor.type_params.iter().any(|tp| tp.name == param.name) {
            let original = param.name;
            param.name = Symbol::intern(&format!("#class#{original}"));
            renamed.insert(
                original,
                Type::TypeVar(crate::types::TypeVar {
                    name: param.name,
                    owner: cls.internal_name,
                    upper_bound: Arc::new(param.upper_bound()),
                    lower_bound: None,
                    capture_id: 0,
                }),
            );
        }
    }
    if !renamed.is_empty() {
        for bound in params.iter_mut().flat_map(|p| &mut p.bounds) {
            *bound = bound
                .substitute_for_owner(&renamed, cls.internal_name)
                .substitute_for_owner(&renamed, Symbol::EMPTY);
        }
    }
    params.extend(ctor.type_params.iter().cloned());
    let names: smallvec::SmallVec<Symbol, 4> = params.iter().map(|tp| tp.name).collect();
    let tag = |ty: &Type| {
        adapt(ty).tag_type_vars_scoped(&names, Some(cls.internal_name), METHOD_TYPE_VAR_TAG)
    };
    for bound in params.iter_mut().flat_map(|p| &mut p.bounds) {
        *bound = tag(bound);
    }
    symbol.type_params = params;
    let subst_return = if let Type::Class(inner) = self_ty {
        let mut ret = Type::Class(ClassType {
            internal_name: inner.internal_name,
            args: inner.args.clone(),
            is_raw: inner.is_raw,
            owner: None,
        });
        if !renamed.is_empty() {
            ret = ret
                .substitute_for_owner(&renamed, cls.internal_name)
                .substitute_for_owner(&renamed, Symbol::EMPTY);
        }
        let tagged = tag(&ret);
        if let Type::Class(mut tagged_ct) = tagged {
            tagged_ct.owner.clone_from(&inner.owner);
            Type::Class(tagged_ct)
        } else {
            tagged
        }
    } else {
        let renamed_self = if renamed.is_empty() {
            self_ty.clone()
        } else {
            self_ty
                .substitute_for_owner(&renamed, cls.internal_name)
                .substitute_for_owner(&renamed, Symbol::EMPTY)
        };
        tag(&renamed_self)
    };
    CandidateMethod {
        symbol,
        owner_is_interface: false,
        subst_params: ctor.params.iter().map(tag).collect(),
        subst_return,
        subst_throws: ctor.throws.iter().map(tag).collect(),
    }
}

fn declared_formal(cand: &CandidateMethod, index: usize, varargs: bool) -> Option<&Type> {
    let params = &cand.subst_params;
    if varargs
        && index >= params.len().saturating_sub(1)
        && let Some(Type::Array(elem)) = params.last()
    {
        return Some(elem);
    }
    params.get(index)
}

fn is_decl_param_more_specific_or_eq(table: &SymbolTable, a: &Type, b: &Type) -> bool {
    // Method variables in different candidates share a temporary owner tag.
    // Equal names alone say nothing about their respective upper bounds.
    if a == b && !type_contains_method_tag(b) {
        return true;
    }
    match (a, b) {
        // Any reference/array type is more specific than a method TypeVar if it satisfies its bound.
        (Type::Array(_) | Type::Class(_), Type::TypeVar(tv)) if tv.owner == METHOD_TYPE_VAR_TAG => {
            is_subtype(table, &a.erasure(), &tv.upper_bound.erasure())
        }
        (Type::TypeVar(ta), Type::TypeVar(tb)) if tb.owner == METHOD_TYPE_VAR_TAG => {
            is_subtype(table, &ta.upper_bound, &tb.upper_bound)
        }
        (Type::TypeVar(_), Type::Array(_)) => false,
        (Type::Array(ae), Type::Array(be)) => is_decl_param_more_specific_or_eq(table, ae, be),
        (Type::Class(ca), Type::Class(cb))
            if ca.internal_name != cb.internal_name && type_contains_method_tag(b) =>
        {
            // Compare the declared arguments in the same generic supertype,
            // before substituting types inferred from the invocation.
            project_supertype(table, ca, cb.internal_name).is_some_and(|projected| {
                is_decl_param_more_specific_or_eq(table, &Type::Class(projected), b)
            })
        }
        (Type::Class(ca), Type::Class(cb))
            if ca.internal_name == cb.internal_name
                && !ca.is_raw
                && !cb.is_raw
                && ca.args.len() == cb.args.len() =>
        {
            ca.args
                .iter()
                .zip(cb.args.iter())
                .all(|(aa, ab)| match (aa, ab) {
                    (TypeArg::Exact(ta), TypeArg::Exact(tb)) => {
                        if type_contains_method_tag(tb) {
                            is_decl_param_more_specific_or_eq(table, ta, tb)
                        } else {
                            !type_contains_method_tag(ta)
                                && crate::types::hierarchy::type_arg_contained_by(table, aa, ab)
                        }
                    }
                    (
                        TypeArg::Exact(_),
                        TypeArg::Wildcard {
                            upper: None,
                            lower: None,
                        },
                    ) => true,
                    (
                        TypeArg::Exact(ta),
                        TypeArg::Wildcard {
                            upper: Some(ub),
                            lower: None,
                        },
                    ) => is_decl_param_more_specific_or_eq(table, ta, ub),
                    _ => crate::types::hierarchy::type_arg_contained_by(table, aa, ab),
                })
        }
        _ => is_subtype(table, a, b),
    }
}

pub(super) fn type_mentions_var(ty: &Type, var_name: Symbol) -> bool {
    match ty {
        Type::TypeVar(tv) => tv.name == var_name,
        Type::Array(elem) => type_mentions_var(elem, var_name),
        Type::Class(ct) => ct.args.iter().any(|arg| match arg {
            TypeArg::Exact(t) => type_mentions_var(t, var_name),
            TypeArg::Wildcard { upper, lower } => {
                upper
                    .as_deref()
                    .is_some_and(|u| type_mentions_var(u, var_name))
                    || lower
                        .as_deref()
                        .is_some_and(|l| type_mentions_var(l, var_name))
            }
        }),
        Type::Intersection(parts) => parts.iter().any(|p| type_mentions_var(p, var_name)),
        _ => false,
    }
}

/// Match the projection of the generic declaration against the source type.
/// Each variable is fixed only by its own position, including nested arguments.
fn collect_pattern_arguments(
    template: &ClassType,
    source: &ClassType,
    fixed: &mut AHashMap<(Symbol, Symbol), TypeArg>,
) {
    if template.internal_name != source.internal_name || source.is_raw {
        return;
    }
    if let (Some(t), Some(s)) = (&template.owner, &source.owner) {
        collect_pattern_arguments(t, s, fixed);
    }
    for (t, s) in template.args.iter().zip(source.args.iter()) {
        let TypeArg::Exact(mut pattern) = t.clone() else {
            continue;
        };
        let mut actual = s.clone();
        while let (Type::Array(p), TypeArg::Exact(Type::Array(a))) = (&pattern, &actual) {
            pattern = (**p).clone();
            actual = TypeArg::Exact((**a).clone());
        }
        match (&pattern, &actual) {
            (Type::TypeVar(tv), _) => {
                let key = (tv.owner, tv.name);
                if matches!(actual, TypeArg::Exact(_)) || !fixed.contains_key(&key) {
                    fixed.insert(key, actual);
                }
            }
            (Type::Class(t), TypeArg::Exact(Type::Class(s))) => {
                collect_pattern_arguments(t, s, fixed);
            }
            _ => {}
        }
    }
}

fn pattern_arguments_fixed(
    table: &SymbolTable,
    dest: &ClassType,
    fixed: &AHashMap<(Symbol, Symbol), TypeArg>,
) -> bool {
    let Some(cls) = table.get_class_sym(dest.internal_name) else {
        return false;
    };
    cls.type_params
        .iter()
        .zip(dest.args.iter())
        .all(|(param, arg)| {
            matches!(
                arg,
                TypeArg::Wildcard {
                    upper: None,
                    lower: None
                }
            ) || fixed
                .get(&(dest.internal_name, param.name))
                .is_some_and(|actual| {
                    crate::types::hierarchy::type_arg_contained_by(table, actual, arg)
                })
        })
        && dest
            .owner
            .as_deref()
            .is_none_or(|o| pattern_arguments_fixed(table, o, fixed))
}

fn is_checked_instanceof(table: &SymbolTable, src: &Type, target: &Type) -> bool {
    // Widening a parameterized type retains its arguments without a runtime test.
    if !is_unchecked_cast_target(target) || is_subtype(table, src, target) {
        return true;
    }
    match (src, target) {
        (Type::TypeVar(tv), _) => {
            if tv.upper_bound.is_object()
                && !tv.owner.is_empty()
                && let Some(cls) = table.get_class(&tv.owner)
                && let Some(tp) = cls.type_params.iter().find(|p| p.name == tv.name)
            {
                let bound = tp.upper_bound();
                if !bound.is_object() {
                    return is_checked_instanceof(table, &bound, target);
                }
            }
            is_checked_instanceof(table, &tv.upper_bound, target)
        }
        (Type::Intersection(parts), _) => parts
            .iter()
            .any(|part| is_checked_instanceof(table, part, target)),
        (Type::Class(source), Type::Class(dest)) => {
            let Some(cls) = table.get_class_sym(dest.internal_name) else {
                return false;
            };
            let template = default_class_type_with_owner(table, &cls);
            let Some(proj) = project_supertype(table, &template, source.internal_name) else {
                return false;
            };
            let mut fixed = AHashMap::new();
            collect_pattern_arguments(&proj, source, &mut fixed);
            // A source type argument may itself be a type variable of the
            // enclosing class, as in Base<T> instanceof Outer<T>.Inner<?>.
            if dest.owner.is_some() {
                for arg in &source.args {
                    if let TypeArg::Exact(Type::TypeVar(tv)) = arg {
                        fixed
                            .entry((tv.owner, tv.name))
                            .or_insert_with(|| arg.clone());
                    }
                }
            }
            pattern_arguments_fixed(table, dest, &fixed)
        }
        (Type::Array(a), Type::Array(b)) => is_checked_instanceof(table, a, b),
        _ => false,
    }
}

/// Return `true` if `target` is a non-reifiable parameterized or type-variable cast target.
fn is_unchecked_cast_target(target: &Type) -> bool {
    match target {
        Type::TypeVar(_) => true,
        Type::Class(ct) => {
            !ct.is_raw
                && (ct
                    .owner
                    .as_deref()
                    .is_some_and(|o| is_unchecked_cast_target(&Type::Class(o.clone())))
                    || ct.args.iter().any(|a| {
                        !matches!(
                            a,
                            TypeArg::Wildcard {
                                upper: None,
                                lower: None
                            }
                        )
                    }))
        }
        Type::Array(elem) => is_unchecked_cast_target(elem),
        _ => false,
    }
}

/// Return `true` if converting `source` to `target` performs an unchecked raw-to-parameterized
/// conversion (JLS §5.1.9), such as `List<String> xs = new ArrayList();`.
fn is_unchecked_raw_conversion(table: &SymbolTable, target: &Type, source: &Type) -> bool {
    let (Type::Class(t_ct), Type::Class(s_ct)) = (target, source) else {
        return false;
    };
    if t_ct.is_raw || t_ct.args.is_empty() {
        return false;
    }
    let all_unbounded_wildcards = t_ct.args.iter().all(|a| {
        matches!(
            a,
            TypeArg::Wildcard {
                upper: None,
                lower: None
            }
        )
    });
    if all_unbounded_wildcards {
        return false;
    }
    s_ct.is_raw
        || (s_ct.args.is_empty()
            && table
                .get_class_sym(s_ct.internal_name)
                .is_some_and(|c| !c.type_params.is_empty()))
}

/// Return `true` if `ty` contains a non-denotable type (capture variable, intersection, or null)
/// forbidden on anonymous diamond classes (JLS §15.9.3).
fn type_is_non_denotable(ty: &Type) -> bool {
    match ty {
        Type::Intersection(_) | Type::Null => true,
        Type::TypeVar(tv) => tv.lower_bound.is_some(),
        Type::Array(elem) => type_is_non_denotable(elem),
        Type::Class(ct) => {
            ct.owner
                .as_deref()
                .is_some_and(|o| type_is_non_denotable(&Type::Class(o.clone())))
                || ct.args.iter().any(|arg| match arg {
                    TypeArg::Exact(t) => type_is_non_denotable(t),
                    TypeArg::Wildcard { upper, lower } => {
                        upper.as_deref().is_some_and(type_is_non_denotable)
                            || lower.as_deref().is_some_and(type_is_non_denotable)
                    }
                })
        }
        _ => false,
    }
}

fn is_inferred_exception(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(tv) if tv.owner == METHOD_TYPE_VAR_TAG)
}

/// JLS §18.2.5: only checked exceptions not already covered by a proper
/// throws type constrain the remaining throws variables.
fn constrain_sam_exceptions(
    table: &SymbolTable,
    declared: &[Type],
    thrown: &[Type],
    constraints: &mut Vec<(Type, Type)>,
) -> bool {
    let before = constraints.len();
    for ex in thrown {
        if super::env::is_checked_exception(table, ex)
            && !declared
                .iter()
                .any(|t| !is_inferred_exception(t) && is_subtype(table, ex, t))
        {
            for var in declared.iter().filter(|t| is_inferred_exception(t)) {
                constraints.push((ex.clone(), var.clone()));
            }
        }
    }
    constraints.len() != before
}

/// Return `true` if `ty` contains any `TypeVar` owned by `owner` (e.g. `METHOD_TYPE_VAR_TAG`).
fn type_has_owner_var(ty: &Type, owner: Symbol) -> bool {
    match ty {
        Type::TypeVar(tv) => tv.owner == owner && tv.lower_bound.is_none(),
        Type::Array(elem) => type_has_owner_var(elem, owner),
        Type::Class(ct) => {
            ct.owner
                .as_deref()
                .is_some_and(|o| type_has_owner_var(&Type::Class(o.clone()), owner))
                || ct.args.iter().any(|arg| match arg {
                    TypeArg::Exact(t) => type_has_owner_var(t, owner),
                    TypeArg::Wildcard { upper, lower } => {
                        upper
                            .as_deref()
                            .is_some_and(|u| type_has_owner_var(u, owner))
                            || lower
                                .as_deref()
                                .is_some_and(|l| type_has_owner_var(l, owner))
                    }
                })
        }
        Type::Intersection(parts) => parts.iter().any(|p| type_has_owner_var(p, owner)),
        _ => false,
    }
}

/// Return `true` if `ty` mentions a type variable or non-raw parameterized type (used for raw-receiver unchecked call warnings).
fn type_uses_generics(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(_) => true,
        Type::Array(elem) => type_uses_generics(elem),
        Type::Class(ct) => !ct.is_raw && !ct.args.is_empty(),
        Type::Intersection(parts) => parts.iter().any(type_uses_generics),
        _ => false,
    }
}

/// Helper to query a class symbol safely (used in tests/LSP).
#[must_use]
pub fn lookup_class_symbol(table: &SymbolTable, internal_name: &str) -> Option<Arc<ClassSymbol>> {
    table.get_class(internal_name)
}

#[cfg(test)]
thread_local! {
    static SWITCH_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PERMITTED_EDGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn r4_nested_switch_invocation_work() {
    use crate::sema::enter::{enter_types, resolve_headers};
    let depth = 8;
    let mut arg = String::from("1");
    for _ in 0..depth {
        arg = format!("f(switch(i){{default -> {arg};}})");
    }
    let source = format!(
        "class T {{static int f(int i){{return i;}} static int g(int i){{return {arg};}}}}"
    );
    let id = FileId(0);
    let version = SourceVersion::Java25;
    let mut bag = DiagnosticBag::new();
    let tokens = crate::lexer::lex(id, &source, version, &mut bag);
    let units = [crate::parser::parse(
        id, &source, &tokens, version, &mut bag,
    )];
    let files = [SourceFile::new(id, "T.java", source)];
    let mut table = SymbolTable::new(Arc::new(crate::ClassPathIndex::empty()));
    enter_types(&units, &files, &mut table, &mut bag);
    resolve_headers(&units, &files, &mut table, &mut bag);
    SWITCH_CHECKS.set(0);
    let (_, diagnostics) = check_unit(&units[0], &files[0], &table, version);
    assert!(!diagnostics.has_errors(), "{diagnostics:?}");
    let checks = SWITCH_CHECKS.get();
    assert_eq!(
        checks, depth,
        "each fixed-target switch should be checked once"
    );
}

#[cfg(test)]
fn check_sealed_diamond(selector: &str, pattern: &str) {
    use crate::sema::enter::{enter_types, resolve_headers};
    let mut source = String::from("sealed interface Root permits A0, B0 {}\n");
    let mut parents = String::from("Root");
    for i in 0..10 {
        let next = i + 1;
        let children = if next == 10 {
            String::from("Leaf")
        } else {
            format!("A{next}, B{next}")
        };
        for prefix in ["A", "B"] {
            writeln!(
                source,
                "sealed interface {prefix}{i} extends {parents} permits {children} {{}}"
            )
            .expect("write");
        }
        parents = format!("A{i}, B{i}");
    }
    write!(
        source,
        "final class Leaf implements {parents} {{}} record Box(Root value) {{}}
        class Example {{ int f({selector} x) {{ return switch(x) {{case {pattern} -> 1;}}; }} }}"
    )
    .expect("write");
    let id = FileId(0);
    let version = SourceVersion::Java25;
    let mut bag = DiagnosticBag::new();
    let tokens = crate::lexer::lex(id, &source, version, &mut bag);
    let units = [crate::parser::parse(
        id, &source, &tokens, version, &mut bag,
    )];
    let files = [SourceFile::new(id, "Example.java", source)];
    let mut table = SymbolTable::new(Arc::new(crate::ClassPathIndex::empty()));
    enter_types(&units, &files, &mut table, &mut bag);
    resolve_headers(&units, &files, &mut table, &mut bag);
    PERMITTED_EDGES.set(0);
    let (sema, diagnostics) = check_unit(&units[0], &files[0], &table, version);
    assert!(!diagnostics.has_errors(), "{diagnostics:?}");
    assert_eq!(sema.exhaustive_switches.len(), 1);
    let visited = PERMITTED_EDGES.get();
    // The graph has 40 edges. A path-by-path traversal crosses over 3,000.
    assert!(
        (1..=80).contains(&visited),
        "visited {visited} permitted edges"
    );
}

#[test]
fn sealed_diamond_selector() {
    check_sealed_diamond("Root", "Leaf l");
}

#[test]
fn sealed_diamond_record_component() {
    check_sealed_diamond("Box", "Box(Leaf l)");
}

#[test]
fn check_type_predicate_and_lookup_helpers() {
    let table = SymbolTable::new(Arc::new(crate::classpath::ClassPathIndex::empty()));
    assert!(lookup_class_symbol(&table, "no/such/Class").is_none());

    let mtv = Type::TypeVar(crate::types::TypeVar {
        name: Symbol::intern("M"),
        owner: METHOD_TYPE_VAR_TAG,
        upper_bound: Arc::new(Type::object()),
        lower_bound: None,
        capture_id: 0,
    });
    let owner_ct =
        ClassType::parameterized(Symbol::intern("Outer"), vec![TypeArg::Exact(mtv.clone())]);
    let inner_ct = ClassType::parameterized(
        Symbol::intern("Outer$Inner"),
        vec![TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(mtv.clone())),
        }],
    )
    .with_owner(owner_ct);
    let inner_ty = Type::Class(inner_ct);
    let intersection_ty = Type::Intersection(Arc::from([mtv.clone(), Type::object()]));

    assert!(type_contains_method_tag(&Type::Array(Arc::new(
        mtv.clone()
    ))));
    assert!(type_contains_method_tag(&inner_ty));
    assert!(type_contains_method_tag(&intersection_ty));
    assert!(type_has_owner_var(&inner_ty, METHOD_TYPE_VAR_TAG));
    assert!(type_has_owner_var(&intersection_ty, METHOD_TYPE_VAR_TAG));
    assert!(type_contains_tagged_var(
        &intersection_ty,
        Symbol::intern("M"),
        METHOD_TYPE_VAR_TAG
    ));
    assert!(type_uses_generics(&Type::Array(Arc::new(mtv))));
    assert!(type_uses_generics(&inner_ty));
    assert!(type_uses_generics(&intersection_ty));

    assert!(type_is_non_denotable(&Type::Null));
    assert!(type_is_non_denotable(&intersection_ty));
    assert!(type_is_non_denotable(&Type::Array(Arc::new(Type::Null))));
    let nd_owned = Type::Class(ClassType::simple("Outer$Inner").with_owner(
        ClassType::parameterized(
            Symbol::intern("Outer"),
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(Type::Null)),
                lower: None,
            }],
        ),
    ));
    assert!(type_is_non_denotable(&nd_owned));
    let nd_lower = Type::Class(ClassType::parameterized(
        Symbol::intern("Box"),
        vec![TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(Type::Null)),
        }],
    ));
    assert!(type_is_non_denotable(&nd_lower));
    assert!(!type_is_non_denotable(&Type::Primitive(PrimitiveKind::Int)));

    assert_ne!(
        type_to_class_types(&Type::Array(Arc::new(Type::object()))).len(),
        0
    );
    assert_eq!(type_to_class_types(&Type::Void).len(), 0);
    assert!(primitive_arg_help(&Type::Void).contains("Void"));
    assert!(incompatible_types_help(&Type::Void, &Type::string(), false).contains("void"));
}
