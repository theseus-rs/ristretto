//! Phase 5 semantic analysis: reachability, DA/DU, effectively-final captures, and checked exceptions.
//!
//! Implements JLS §14.22 (reachability and missing returns), JLS §16 (definite assignment and
//! definite unassignment), JLS §4.12.4 (effectively-final captures), and JLS §11.2 (checked
//! exception checking).

#![expect(
    clippy::similar_names,
    reason = "JLS §16 definite-assignment (DA) and definite-unassignment (DU) state pairs use standard da/du suffixes"
)]

use crate::ast::{
    ArrayInit, AssignOp, AstArena, BinaryOp, Block, CompilationUnit, CompilationUnitKind, ExprId,
    ExprKind, ForInit, LambdaBody, LambdaParams, MemberDecl, MethodRefReceiver, ModifierFlags,
    Pattern, Stmt, StmtId, SwitchArm, SwitchArmBody, SwitchBlock, SwitchLabel, TryResource,
    TypeDecl, TypeRef, UnaryOp,
};
use crate::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode, Label};
use crate::intern::Symbol;
use crate::sema::const_eval::ConstValue;
use crate::sema::env::{
    ClassKind, Resolution, SymbolTable, UnitSema, is_checked_exception, is_exception_covered,
};
use crate::span::{SourceFile, Span};
use crate::types::Type;
use ahash::{AHashMap, AHashSet};

/// Run Phase 5 control-flow, definite-assignment, effectively-final, and checked-exception
/// analysis on a single [`CompilationUnit`].
pub fn check_flow(
    unit: &CompilationUnit,
    file: &SourceFile,
    sema: &UnitSema,
    symbols: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    let default_lint = crate::options::LintOptions::default();
    check_flow_with_lint(unit, file, sema, symbols, &default_lint, diagnostics);
}

/// Run Phase 5 analysis on a single [`CompilationUnit`] with explicit lint settings.
pub fn check_flow_with_lint(
    unit: &CompilationUnit,
    file: &SourceFile,
    sema: &UnitSema,
    symbols: &SymbolTable,
    lint: &crate::options::LintOptions,
    diagnostics: &mut DiagnosticBag,
) {
    let arena = &unit.arena;
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                check_type_flow(
                    decl,
                    &pkg,
                    None,
                    &[],
                    arena,
                    sema,
                    symbols,
                    lint,
                    diagnostics,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let cname = compact_class_name(file);
            check_class_members_flow(
                &cname,
                ClassKind::Class,
                members,
                &[],
                arena,
                sema,
                symbols,
                lint,
                diagnostics,
            );
        }
        CompilationUnitKind::Modular(_) => {}
    }
}

fn compact_class_name(file: &SourceFile) -> String {
    file.path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Main")
        .to_string()
}

fn type_internal_name(
    decl: &TypeDecl,
    pkg: &str,
    enclosing: Option<&str>,
    symbols: &SymbolTable,
) -> Option<String> {
    let name = decl.name()?.name;
    let span = decl.span();
    if let Some(local) = symbols.local_class_names.get(&(span.file, span)) {
        return Some(local.to_string());
    }
    Some(match enclosing {
        Some(enc) => format!("{enc}${name}"),
        None if pkg.is_empty() => name.to_string(),
        None => format!("{pkg}/{name}"),
    })
}

#[expect(clippy::too_many_arguments, reason = "flow analysis context")]
fn check_type_flow(
    decl: &TypeDecl,
    pkg: &str,
    enclosing: Option<&str>,
    inherited_suppressed: &[AHashSet<String>],
    arena: &AstArena,
    sema: &UnitSema,
    symbols: &SymbolTable,
    lint: &crate::options::LintOptions,
    diagnostics: &mut DiagnosticBag,
) {
    let Some(internal_name) = type_internal_name(decl, pkg, enclosing, symbols) else {
        return;
    };
    let (kind, decl_anns, members) = match decl {
        TypeDecl::Class(d) => (
            ClassKind::Class,
            d.modifiers.annotations.as_slice(),
            d.members.as_slice(),
        ),
        TypeDecl::Interface(d) => (
            ClassKind::Interface,
            d.modifiers.annotations.as_slice(),
            d.members.as_slice(),
        ),
        TypeDecl::Enum(d) => {
            // Enum constant arguments execute in `<clinit>` (no checked exceptions allowed).
            let mut enum_arg_analyzer = FlowAnalyzer::new(
                &internal_name,
                arena,
                sema,
                symbols,
                lint,
                diagnostics,
                vec![],
            );
            enum_arg_analyzer.suppressed_warnings = inherited_suppressed.to_vec();
            let pushed = enum_arg_analyzer.push_suppress_annotations(&d.modifiers.annotations);
            for (idx, c) in d.constants.iter().enumerate() {
                if let Some(throws) = sema.ctor_call_throws.get(&c.span) {
                    for ty in throws {
                        enum_arg_analyzer.record_thrown_exception(ty, c.span);
                    }
                }
                for &arg in &c.args {
                    enum_arg_analyzer.check_expr(arg);
                }
                if let Some(body) = &c.body {
                    let anon_name = symbols
                        .local_class_names
                        .get(&(c.span.file, c.span))
                        .map_or_else(
                            || format!("{internal_name}${}", idx + 1),
                            ToString::to_string,
                        );
                    check_class_members_flow(
                        &anon_name,
                        ClassKind::Class,
                        body,
                        &enum_arg_analyzer.suppressed_warnings,
                        arena,
                        sema,
                        symbols,
                        lint,
                        enum_arg_analyzer.diagnostics,
                    );
                }
            }
            enum_arg_analyzer.verify_effectively_final_captures();
            if pushed {
                let _ = enum_arg_analyzer.suppressed_warnings.pop();
            }
            (
                ClassKind::Enum,
                d.modifiers.annotations.as_slice(),
                d.members.as_slice(),
            )
        }
        TypeDecl::Annotation(d) => (
            ClassKind::Annotation,
            d.modifiers.annotations.as_slice(),
            d.members.as_slice(),
        ),
        TypeDecl::Record(d) => (
            ClassKind::Record,
            d.modifiers.annotations.as_slice(),
            d.members.as_slice(),
        ),
        TypeDecl::Error(_) => return,
    };
    let mut class_suppressed = inherited_suppressed.to_vec();
    let ann_set = collect_suppress_warnings(arena, decl_anns);
    if !ann_set.is_empty() {
        class_suppressed.push(ann_set);
    }
    check_class_members_flow(
        &internal_name,
        kind,
        members,
        &class_suppressed,
        arena,
        sema,
        symbols,
        lint,
        diagnostics,
    );
}

fn check_default_constructor_throws(
    name: Symbol,
    name_span: Span,
    sema: &UnitSema,
    symbols: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    let Some(throws) = sema.implicit_super_throws.get(&(name, name_span)) else {
        return;
    };
    for ex in throws {
        if is_checked_exception(symbols, ex) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::EXCEPTION,
                    name_span,
                    format!(
                        "unreported exception {ex} in default constructor; must be caught or declared to be thrown"
                    ),
                )
                .with_help(format!(
                    "declare an explicit constructor with `throws {ex}` because the superclass constructor throws `{ex}`"
                )),
            );
        }
    }
}

#[expect(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "Coordinates static/instance blank-final initialization, constructors, methods, and nested types"
)]
fn check_class_members_flow(
    internal_name: &str,
    kind: ClassKind,
    members: &[MemberDecl],
    inherited_suppressed: &[AHashSet<String>],
    arena: &AstArena,
    sema: &UnitSema,
    symbols: &SymbolTable,
    lint: &crate::options::LintOptions,
    diagnostics: &mut DiagnosticBag,
) {
    let is_iface_or_annot = matches!(kind, ClassKind::Interface | ClassKind::Annotation);
    let pkg = internal_name
        .rsplit_once('/')
        .map_or("", |(p, _)| p)
        .to_string();

    // 1. Collect blank final fields (static and instance) and explicit constructor throws.
    let mut blank_static_finals: Vec<(Symbol, Span)> = Vec::new();
    let mut blank_instance_finals: Vec<(Symbol, Span)> = Vec::new();
    let mut record_component_finals: Vec<(Symbol, Span)> = Vec::new();
    if matches!(kind, ClassKind::Record)
        && let Some(cls) = symbols.get_class_sym(Symbol::intern(internal_name))
    {
        for rc in &cls.record_components {
            record_component_finals.push((Symbol::intern(&rc.name), rc.span));
        }
    }
    let mut ctor_throws_lists: Vec<Vec<Type>> = Vec::new();
    let mut has_explicit_ctor = false;

    if !is_iface_or_annot {
        for member in members {
            match member {
                MemberDecl::Field(f) if f.modifiers.flags.contains(ModifierFlags::FINAL) => {
                    let is_static = f.modifiers.flags.contains(ModifierFlags::STATIC);
                    for decl in &f.declarators {
                        if decl.init.is_none() {
                            if is_static {
                                blank_static_finals.push((decl.name.name, decl.name.span));
                            } else {
                                blank_instance_finals.push((decl.name.name, decl.name.span));
                            }
                        }
                    }
                }
                MemberDecl::Constructor(c) => {
                    has_explicit_ctor = true;
                    ctor_throws_lists
                        .push(sema.member_throws.get(&c.span).cloned().unwrap_or_default());
                }
                MemberDecl::CompactConstructor(_) => {
                    has_explicit_ctor = true;
                    ctor_throws_lists.push(Vec::new());
                }
                _ => {}
            }
        }
    }

    // JLS §11.2.3: instance initializers and instance field initializers may throw checked
    // exceptions that are declared by EVERY explicit constructor of the class.
    let inst_init_allowed_throws = intersect_all_throws(symbols, &ctor_throws_lists);

    // 2. Analyze static field initializers and `static { ... }` blocks in source order.
    {
        let mut static_analyzer = FlowAnalyzer::new(
            internal_name,
            arena,
            sema,
            symbols,
            lint,
            diagnostics,
            Vec::new(),
        );
        static_analyzer.suppressed_warnings = inherited_suppressed.to_vec();
        let mut static_field_ids: Vec<(usize, Symbol, Span)> =
            Vec::with_capacity(blank_static_finals.len());
        for &(name, span) in &blank_static_finals {
            let id = static_analyzer.declare_var(name, span, true, true, true, false);
            static_field_ids.push((id, name, span));
        }
        let mut static_alive = true;
        for member in members {
            match member {
                MemberDecl::Field(f)
                    if is_iface_or_annot || f.modifiers.flags.contains(ModifierFlags::STATIC) =>
                {
                    let pushed =
                        static_analyzer.push_suppress_annotations(&f.modifiers.annotations);
                    for decl in &f.declarators {
                        if let Some(init) = decl.init {
                            static_analyzer.check_expr(init);
                        }
                    }
                    if pushed {
                        let _ = static_analyzer.suppressed_warnings.pop();
                    }
                }
                MemberDecl::Initializer {
                    is_static: true,
                    block,
                    ..
                } if !static_analyzer.check_block(block, true) => {
                    static_alive = false;
                    static_analyzer.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::REACHABILITY,
                        block.span,
                        "initializer must be able to complete normally",
                    ));
                }
                _ => {}
            }
        }
        static_analyzer.verify_effectively_final_captures();
        if static_alive && !is_iface_or_annot && !static_analyzer.saw_error_stmt {
            for (id, name, span) in static_field_ids {
                if !static_analyzer.da.contains(id) {
                    static_analyzer.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            span,
                            format!("variable {name} might not have been initialized"),
                        )
                        .with_help(format!(
                            "initialize `static final` field `{name}` at its declaration or in a `static {{ ... }}` initializer block"
                        )),
                    );
                }
            }
        }
    }

    // 3. Analyze instance field initializers and instance `{ ... }` blocks in source order.
    let (
        inst_init_da,
        inst_init_du,
        inst_init_written,
        inst_init_reported,
        inst_init_alive,
        inst_had_error,
    ) = {
        let mut inst_analyzer = FlowAnalyzer::new(
            internal_name,
            arena,
            sema,
            symbols,
            lint,
            diagnostics,
            inst_init_allowed_throws,
        );
        inst_analyzer.suppressed_warnings = inherited_suppressed.to_vec();
        for &(name, span) in &blank_instance_finals {
            inst_analyzer.declare_var(name, span, true, true, true, false);
        }
        let (prologue_da, prologue_du) = inst_analyzer
            .prologue_state(members, blank_instance_finals.iter().copied().enumerate());
        inst_analyzer.da = prologue_da;
        inst_analyzer.du = prologue_du;
        inst_analyzer.reachable_writes = Some(VarSet::empty());
        let mut inst_alive = true;
        for member in members {
            match member {
                MemberDecl::Field(f)
                    if !is_iface_or_annot && !f.modifiers.flags.contains(ModifierFlags::STATIC) =>
                {
                    let pushed = inst_analyzer.push_suppress_annotations(&f.modifiers.annotations);
                    for decl in &f.declarators {
                        if let Some(init) = decl.init {
                            inst_analyzer.check_expr(init);
                        }
                    }
                    if pushed {
                        let _ = inst_analyzer.suppressed_warnings.pop();
                    }
                }
                MemberDecl::Initializer {
                    is_static: false,
                    block,
                    ..
                } if !inst_analyzer.check_block(block, true) => {
                    inst_alive = false;
                    inst_analyzer.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::REACHABILITY,
                        block.span,
                        "initializer must be able to complete normally",
                    ));
                }
                _ => {}
            }
        }
        inst_analyzer.verify_effectively_final_captures();
        let written = inst_analyzer
            .reachable_writes
            .take()
            .unwrap_or_else(VarSet::empty);
        let reported = inst_analyzer.reported_already_assigned.clone();
        // Extract the pure effect of the instance initializers (excluding prologue DA/DU
        // inherited only for checking reads/writes inside the initializers themselves).
        let mut pure_da = VarSet::empty();
        let mut pure_du = VarSet::empty();
        for id in 0..blank_instance_finals.len() {
            if written.contains(id) {
                if inst_analyzer.da.contains(id) {
                    pure_da.insert(id);
                }
                if inst_analyzer.du.contains(id) {
                    pure_du.insert(id);
                }
            } else {
                pure_du.insert(id);
            }
        }
        (
            pure_da,
            pure_du,
            written,
            reported,
            inst_alive,
            inst_analyzer.saw_error_stmt,
        )
    };

    // 4. Default constructor checks when no explicit constructor is declared (normal classes and enums).
    if !has_explicit_ctor && matches!(kind, ClassKind::Class | ClassKind::Enum) {
        let cls_sym = Symbol::intern(internal_name);
        if let Some(cls) = symbols.get_class_sym(cls_sym) {
            check_default_constructor_throws(cls_sym, cls.name_span, sema, symbols, diagnostics);
            if inst_init_alive && !inst_had_error {
                for (idx, (name, span)) in blank_instance_finals.iter().enumerate() {
                    if !inst_init_da.contains(idx) {
                        diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::FLOW,
                                *span,
                                format!("variable {name} might not have been initialized"),
                            )
                            .with_help(format!(
                                "initialize `final` field `{name}` at its declaration, in an instance initializer, or in a constructor"
                            )),
                        );
                    }
                }
            }
        }
    }

    // 5. Analyze methods, constructors, compact constructors, and nested types.
    for member in members {
        match member {
            MemberDecl::Method(m) => {
                if let Some(body) = &m.body {
                    let allowed = sema.member_throws.get(&m.span).cloned().unwrap_or_default();
                    let (throws_span, has_throws) = if let Some(last) = m.throws.last() {
                        let end = last.span().range.end;
                        (
                            Span::new(last.span().file, crate::span::TextRange::new(end, end)),
                            true,
                        )
                    } else {
                        (
                            Span::new(
                                body.span.file,
                                crate::span::TextRange::new(
                                    body.span.range.start,
                                    body.span.range.start,
                                ),
                            ),
                            false,
                        )
                    };
                    let mut analyzer = FlowAnalyzer::new(
                        internal_name,
                        arena,
                        sema,
                        symbols,
                        lint,
                        diagnostics,
                        allowed,
                    )
                    .with_enclosing_span(m.name.span)
                    .with_enclosing_method(m.name.span)
                    .with_throws_insert(throws_span, has_throws);
                    for p in &m.params {
                        analyzer.declare_var(
                            p.name.name,
                            p.name.span,
                            p.modifiers.flags.contains(ModifierFlags::FINAL),
                            false,
                            false,
                            true,
                        );
                    }
                    analyzer.suppressed_warnings = inherited_suppressed.to_vec();
                    let pushed = analyzer.push_suppress_annotations(&m.modifiers.annotations);
                    let completes_normally = analyzer.check_block(body, true);
                    if pushed {
                        let _ = analyzer.suppressed_warnings.pop();
                    }
                    analyzer.verify_effectively_final_captures();
                    let is_void_or_error =
                        matches!(m.return_type, TypeRef::Void(_) | TypeRef::Error(_))
                            || symbols.get_class(internal_name).is_some_and(|cls| {
                                cls.methods
                                    .iter()
                                    .find(|ms| ms.span == m.name.span)
                                    .is_some_and(|ms| ms.return_type.contains_error())
                            });
                    if !is_void_or_error && completes_normally && !analyzer.saw_error_stmt {
                        let end = body.span.range.end;
                        let closing_span = Span::new(
                            body.span.file,
                            crate::span::TextRange::new(end.saturating_sub(1), end),
                        );
                        let ret_str = format_type_ref(&m.return_type);
                        let mut diag = Diagnostic::error(
                            DiagnosticCode::MISSING_RETURN,
                            closing_span,
                            "missing return statement",
                        )
                        .with_help(format!(
                            "ensure every control-flow path returns a value of type `{ret_str}` or throws an exception"
                        ));
                        let ret_span = m.return_type.span();
                        if !ret_span.file.is_synthetic() && ret_span != closing_span {
                            diag = diag.with_label(Label::secondary(
                                ret_span,
                                format!("expected return value of type `{ret_str}` because of this return type"),
                            ));
                        }
                        analyzer.diagnostics.push(diag);
                    }
                }
            }
            MemberDecl::Constructor(c) => {
                let allowed = sema.member_throws.get(&c.span).cloned().unwrap_or_default();
                let (throws_span, has_throws) = if let Some(last) = c.throws.last() {
                    let end = last.span().range.end;
                    (
                        Span::new(last.span().file, crate::span::TextRange::new(end, end)),
                        true,
                    )
                } else {
                    (
                        Span::new(
                            c.body.span.file,
                            crate::span::TextRange::new(
                                c.body.span.range.start,
                                c.body.span.range.start,
                            ),
                        ),
                        false,
                    )
                };
                let mut analyzer = FlowAnalyzer::new(
                    internal_name,
                    arena,
                    sema,
                    symbols,
                    lint,
                    diagnostics,
                    allowed,
                )
                .with_enclosing_span(c.name.span)
                .with_throws_insert(throws_span, has_throws);
                let mut delegates_to_this = false;
                let mut has_explicit_call = false;
                for &stmt_id in arena.stmt_list(c.body.stmts) {
                    if let Stmt::ExplicitConstructorCall(call) = arena.stmt(stmt_id) {
                        has_explicit_call = true;
                        if !call.is_super {
                            delegates_to_this = true;
                        }
                        break;
                    }
                }
                if !has_explicit_call {
                    let cls_sym = Symbol::intern(internal_name);
                    if let Some(throws) = sema.implicit_super_throws.get(&(cls_sym, c.name.span)) {
                        for ex in throws {
                            analyzer.record_thrown_exception_with_origin(
                                ex,
                                c.name.span,
                                Some("thrown by implicit `super()` constructor call".to_string()),
                            );
                        }
                    }
                }
                // Pre-register blank instance finals:
                // - Delegating constructors (`this(...)`) treat blank finals as assigned (cannot be assigned).
                // - Non-delegating constructors with an explicit `super(...)` start the prologue with empty DA
                //   and full DU, merging the instance-initializer DA/DU effect immediately after `super(...)`.
                // - Non-delegating constructors without explicit `super(...)` run implicit `super()` +
                //   instance initializers at entry.
                let mut field_ids: Vec<(usize, Symbol, Span)> =
                    Vec::with_capacity(blank_instance_finals.len() + record_component_finals.len());
                let mut blank_field_ids: Vec<(usize, Symbol, Span)> =
                    Vec::with_capacity(blank_instance_finals.len());
                for (idx, &(name, span)) in blank_instance_finals.iter().enumerate() {
                    let id = analyzer.declare_var(name, span, true, true, true, false);
                    let var_count = analyzer.vars.len();
                    if delegates_to_this {
                        analyzer.da.insert(id);
                        analyzer.du.remove(id, var_count);
                    } else if !has_explicit_call {
                        if inst_init_da.contains(idx) {
                            analyzer.da.insert(id);
                        } else {
                            analyzer.da.remove(id, var_count);
                        }
                        if inst_init_du.contains(idx) {
                            analyzer.du.insert(id);
                        } else {
                            analyzer.du.remove(id, var_count);
                        }
                    }
                    field_ids.push((id, name, span));
                    blank_field_ids.push((id, name, span));
                }
                for &(name, span) in &record_component_finals {
                    let id = analyzer.declare_var(name, span, true, true, true, delegates_to_this);
                    field_ids.push((id, name, span));
                }
                if !delegates_to_this && has_explicit_call && !blank_field_ids.is_empty() {
                    analyzer.pending_inst_init = Some(PendingInstInit {
                        fields: blank_field_ids
                            .iter()
                            .enumerate()
                            .map(|(idx, &(id, name, span))| (idx, id, name, span))
                            .collect(),
                        da: inst_init_da.clone(),
                        du: inst_init_du.clone(),
                        written: inst_init_written.clone(),
                        already_reported: inst_init_reported.clone(),
                    });
                }
                for p in &c.params {
                    analyzer.declare_var(
                        p.name.name,
                        p.name.span,
                        p.modifiers.flags.contains(ModifierFlags::FINAL),
                        false,
                        false,
                        true,
                    );
                }
                analyzer.suppressed_warnings = inherited_suppressed.to_vec();
                let pushed = analyzer.push_suppress_annotations(&c.modifiers.annotations);
                if inst_init_alive && !delegates_to_this {
                    analyzer.ctor_blank_finals.clone_from(&field_ids);
                }
                let completes_normally = analyzer.check_block(&c.body, true);
                analyzer.pending_inst_init = None;
                analyzer.ctor_blank_finals.clear();
                if pushed {
                    let _ = analyzer.suppressed_warnings.pop();
                }
                analyzer.verify_effectively_final_captures();
                if completes_normally
                    && inst_init_alive
                    && !delegates_to_this
                    && !analyzer.saw_error_stmt
                    && !inst_had_error
                {
                    let end = c.body.span.range.end;
                    let closing_span = Span::new(
                        c.body.span.file,
                        crate::span::TextRange::new(end.saturating_sub(1), end),
                    );
                    for (id, name, field_span) in field_ids {
                        if !analyzer.da.contains(id) {
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::FLOW,
                                closing_span,
                                format!("variable {name} might not have been initialized"),
                            )
                            .with_help(format!(
                                "assign `final` field `{name}` on every path through this constructor, or initialize it at its declaration"
                            ));
                            if !field_span.file.is_synthetic() && field_span != closing_span {
                                diag = diag.with_label(Label::secondary(
                                    field_span,
                                    "declared `final` here without an initializer",
                                ));
                            }
                            analyzer.diagnostics.push(diag);
                        }
                    }
                }
            }
            MemberDecl::CompactConstructor(cc) => {
                let mut analyzer = FlowAnalyzer::new(
                    internal_name,
                    arena,
                    sema,
                    symbols,
                    lint,
                    diagnostics,
                    Vec::new(),
                );
                analyzer.suppressed_warnings = inherited_suppressed.to_vec();
                let pushed = analyzer.push_suppress_annotations(&cc.modifiers.annotations);
                for &(name, span) in &record_component_finals {
                    // The parameter is assigned on entry. The field is assigned after the body.
                    analyzer.declare_var(name, span, true, true, true, false);
                    analyzer.declare_var(name, span, false, false, false, true);
                }
                let _ = analyzer.check_block(&cc.body, true);
                if pushed {
                    let _ = analyzer.suppressed_warnings.pop();
                }
                analyzer.verify_effectively_final_captures();
            }
            MemberDecl::Type(nested) => {
                check_type_flow(
                    nested,
                    &pkg,
                    Some(internal_name),
                    inherited_suppressed,
                    arena,
                    sema,
                    symbols,
                    lint,
                    diagnostics,
                );
            }
            MemberDecl::Field(_)
            | MemberDecl::Initializer { .. }
            | MemberDecl::Empty(_)
            | MemberDecl::Error(_) => {}
        }
    }
}

/// Dense variable bitset with inline `u64` fast path (`<= 64` variables = zero heap allocation)
/// and an explicit `Top` lattice element representing unreachable code (every variable is both
/// DA and DU per JLS §16).
#[derive(Clone, Debug, PartialEq, Eq)]
enum VarSet {
    Top,
    Small(u64),
    Large(Vec<u64>),
}

impl VarSet {
    const fn empty() -> Self {
        Self::Small(0)
    }

    fn contains(&self, id: usize) -> bool {
        match self {
            Self::Top => true,
            Self::Small(bits) => id < 64 && (bits & (1u64 << id)) != 0,
            Self::Large(words) => words
                .get(id / 64)
                .is_some_and(|w| (w & (1u64 << (id % 64))) != 0),
        }
    }

    fn insert(&mut self, id: usize) {
        match self {
            Self::Top => {}
            Self::Small(bits) => {
                if id < 64 {
                    *bits |= 1u64 << id;
                } else {
                    let mut words = vec![0u64; (id / 64) + 1];
                    if let Some(w0) = words.first_mut() {
                        *w0 = *bits;
                    }
                    if let Some(w) = words.get_mut(id / 64) {
                        *w |= 1u64 << (id % 64);
                    }
                    *self = Self::Large(words);
                }
            }
            Self::Large(words) => {
                let word = id / 64;
                if word >= words.len() {
                    words.resize(word + 1, 0);
                }
                if let Some(w) = words.get_mut(word) {
                    *w |= 1u64 << (id % 64);
                }
            }
        }
    }

    const fn is_top(&self) -> bool {
        matches!(self, Self::Top)
    }

    fn remove(&mut self, id: usize, var_count: usize) {
        match self {
            Self::Top => {
                // Materialize `Top` into a concrete bitset over `0..count` with `id` cleared so
                // subsequent declarations and assignments in dead/constant-false regions still
                // track definite assignment and definite unassignment accurately (JLS §16).
                let count = var_count.max(id + 1);
                if count <= 64 {
                    let all = if count == 64 {
                        u64::MAX
                    } else {
                        (1u64 << count) - 1
                    };
                    *self = Self::Small(all & !(1u64 << id));
                } else {
                    let num_words = count.div_ceil(64);
                    let mut words = vec![u64::MAX; num_words];
                    let rem = count % 64;
                    if rem != 0
                        && let Some(last) = words.last_mut()
                    {
                        *last = (1u64 << rem) - 1;
                    }
                    if let Some(w) = words.get_mut(id / 64) {
                        *w &= !(1u64 << (id % 64));
                    }
                    *self = Self::Large(words);
                }
            }
            Self::Small(bits) => {
                if id < 64 {
                    *bits &= !(1u64 << id);
                }
            }
            Self::Large(words) => {
                if let Some(w) = words.get_mut(id / 64) {
                    *w &= !(1u64 << (id % 64));
                }
            }
        }
    }

    fn intersect_with(&mut self, other: &Self) {
        match (&mut *self, other) {
            (_, Self::Top) => {}
            (Self::Top, _) => *self = other.clone(),
            (Self::Small(a), Self::Small(b)) => *a &= *b,
            (Self::Small(a), Self::Large(b)) => *a &= b.first().copied().unwrap_or(0),
            (Self::Large(a), Self::Small(b)) => {
                let first = a.first().copied().unwrap_or(0) & *b;
                *self = Self::Small(first);
            }
            (Self::Large(a), Self::Large(b)) => {
                let min_len = a.len().min(b.len());
                a.truncate(min_len);
                for (wa, wb) in a.iter_mut().zip(b.iter()) {
                    *wa &= *wb;
                }
            }
        }
    }

    fn union_with(&mut self, other: &Self) {
        match (&mut *self, other) {
            (Self::Top, _) => {}
            (_, Self::Top) => *self = Self::Top,
            (Self::Small(a), Self::Small(b)) => *a |= *b,
            (Self::Small(a), Self::Large(b)) => {
                let mut words = b.clone();
                if let Some(first) = words.first_mut() {
                    *first |= *a;
                }
                *self = Self::Large(words);
            }
            (Self::Large(a), Self::Small(b)) => {
                if let Some(first) = a.first_mut() {
                    *first |= *b;
                } else {
                    a.push(*b);
                }
            }
            (Self::Large(a), Self::Large(b)) => {
                if b.len() > a.len() {
                    a.resize(b.len(), 0);
                }
                for (wa, wb) in a.iter_mut().zip(b.iter()) {
                    *wa |= *wb;
                }
            }
        }
    }

    /// Return `true` if every bit set in `self` is also set in `other` (ignoring bits >= `limit`).
    fn is_subset_of(&self, other: &Self, limit: usize) -> bool {
        if matches!(other, Self::Top) {
            return true;
        }
        for id in 0..limit {
            if self.contains(id) && !other.contains(id) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
struct BoolState {
    da_true: VarSet,
    du_true: VarSet,
    da_false: VarSet,
    du_false: VarSet,
    true_possible: bool,
    false_possible: bool,
}

impl BoolState {
    fn from_pair(da: VarSet, du: VarSet) -> Self {
        Self {
            da_true: da.clone(),
            du_true: du.clone(),
            da_false: da,
            du_false: du,
            true_possible: true,
            false_possible: true,
        }
    }

    const fn unreachable() -> Self {
        Self {
            da_true: VarSet::Top,
            du_true: VarSet::Top,
            da_false: VarSet::Top,
            du_false: VarSet::Top,
            true_possible: false,
            false_possible: false,
        }
    }

    fn intersect_with(&mut self, other: &Self) {
        self.da_true.intersect_with(&other.da_true);
        self.du_true.intersect_with(&other.du_true);
        self.da_false.intersect_with(&other.da_false);
        self.du_false.intersect_with(&other.du_false);
        self.true_possible |= other.true_possible;
        self.false_possible |= other.false_possible;
    }

    fn merge_normal(self) -> (VarSet, VarSet) {
        let mut da = self.da_true;
        da.intersect_with(&self.da_false);
        let mut du = self.du_true;
        du.intersect_with(&self.du_false);
        (da, du)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CaptureKind {
    Lambda,
    InnerClass,
    TryResource,
    Guard,
}

#[derive(Clone, Debug)]
struct TrackedVar {
    name: Symbol,
    decl_span: Span,
    is_blank_final: bool,
    is_field: bool,
    scope_depth: usize,
    /// `true` if this local variable was assigned when not definitely unassigned, or via
    /// compound assignment / `++` / `--`, or from a nested scope (not effectively final).
    mutated_non_ef: bool,
    /// First span where this local variable was mutated in a way that violates effective finality.
    mutated_span: Option<Span>,
    /// First span where this variable was assigned (used for blank-final reassignment context).
    first_assign_span: Option<Span>,
    captures: Vec<(Span, CaptureKind)>,
}

#[derive(Clone, Debug)]
struct PendingInstInit {
    /// `(init_bit_idx, analyzer_var_id, field_name, field_span)`
    fields: Vec<(usize, usize, Symbol, Span)>,
    da: VarSet,
    du: VarSet,
    written: VarSet,
    already_reported: VarSet,
}

#[derive(Clone, Debug)]
struct FlowTarget {
    label: Option<Symbol>,
    is_loop: bool,
    is_switch: bool,
    is_switch_expr: bool,
    break_da: Option<VarSet>,
    break_du: Option<VarSet>,
    continue_da: Option<VarSet>,
    continue_du: Option<VarSet>,
    yields: Option<Box<BoolState>>,
}

impl FlowTarget {
    const fn new(
        label: Option<Symbol>,
        is_loop: bool,
        is_switch: bool,
        is_switch_expr: bool,
    ) -> Self {
        Self {
            label,
            is_loop,
            is_switch,
            is_switch_expr,
            break_da: None,
            break_du: None,
            continue_da: None,
            continue_du: None,
            yields: None,
        }
    }

    fn record_yield(&mut self, state: BoolState) {
        if let Some(prev) = &mut self.yields {
            prev.intersect_with(&state);
        } else {
            self.yields = Some(Box::new(state));
        }
    }
}

#[derive(Clone, Debug)]
enum ExceptionScope {
    Deferred {
        throws: Vec<(Type, Span, Option<String>)>,
        ctor_returns: Vec<(Span, VarSet)>,
    },
    Boundary {
        allowed: Vec<Type>,
        propagate_to_parent: bool,
        is_lambda: bool,
        enclosing_span: Option<Span>,
    },
    TryCatch {
        caught: Vec<Type>,
        thrown_in_try: Vec<Type>,
    },
}

enum ExcScopeSnapshot {
    Deferred {
        throws_len: usize,
        ctor_returns_len: usize,
    },
    TryCatch {
        thrown_len: usize,
    },
    Boundary,
}

struct LoopSnapshot {
    diag_len: usize,
    var_state: Vec<(bool, Option<Span>, Option<Span>, usize)>,
    exc_state: Vec<ExcScopeSnapshot>,
}

struct FlowAnalyzer<'a> {
    current_class: String,
    arena: &'a AstArena,
    sema: &'a UnitSema,
    symbols: &'a SymbolTable,
    lint: &'a crate::options::LintOptions,
    diagnostics: &'a mut DiagnosticBag,
    vars: Vec<TrackedVar>,
    // Compact constructor parameters and their component fields have the same span.
    locals_by_span: AHashMap<Span, usize>,
    fields_by_span: AHashMap<Span, usize>,
    da: VarSet,
    du: VarSet,
    scope_depth: usize,
    /// When analyzing a `switch` `when` guard, any local variable with `id < limit` was declared
    /// outside the guard and must be effectively final (without bumping `scope_depth`, so
    /// constructor blank-final fields and guard-bound pattern variables keep their true depth).
    guard_var_limit: Option<usize>,
    inner_capture_kind: CaptureKind,
    flow_targets: Vec<FlowTarget>,
    pending_label: Option<Symbol>,
    exc_scopes: Vec<ExceptionScope>,
    /// JLS §11.2.2 precise rethrow table: maps a `catch` parameter `decl_span` to the exact
    /// checked exception types thrown in the corresponding `try` block that match this `catch`.
    catch_precise_throws: AHashMap<Span, Vec<Type>>,
    /// Variables written anywhere in the currently enclosing `try` block(s) (used for conservative
    /// JLS §16.2.15 DU into `catch` and `finally` blocks).
    try_written_stack: Vec<VarSet>,
    /// Tracks reachable tracked-variable writes during instance-initializer analysis.
    reachable_writes: Option<VarSet>,
    /// Blank-final variables that already received a "might already have been assigned" error.
    reported_already_assigned: VarSet,
    /// Pending instance-initializer DA/DU effect to apply at `super(...)` in a constructor body.
    pending_inst_init: Option<PendingInstInit>,
    /// Prevent duplicate uninitialized-read diagnostics on identical `(var_id, use_span)` pairs.
    reported_uninit: AHashSet<(usize, Span)>,
    /// Blank-final instance fields that must be definitely assigned on every `return;` in the
    /// active non-delegating constructor (JLS §16.9).
    ctor_blank_finals: Vec<(usize, Symbol, Span)>,
    /// Active `@SuppressWarnings(...)` scopes enclosing the current declaration.
    suppressed_warnings: Vec<AHashSet<String>>,
    /// Set when an error-recovery statement (`Stmt::Error`) was encountered in the active body,
    /// suppressing cascading missing-return and definite-assignment diagnostics.
    saw_error_stmt: bool,
    /// Insertion span right before the active method/constructor `{` and whether a `throws` clause
    /// already exists, used to attach `add throws ...` quick-fix suggestions.
    throws_insert: Option<(Span, bool)>,
    /// Name span of the active enclosing method declaration (used to verify `@Override` `throws`
    /// compatibility before suggesting `add throws ...`).
    enclosing_method_span: Option<Span>,
    /// Span of the innermost statement currently being analyzed, used for multi-edit `try`/`catch`
    /// wrapping quick-fix suggestions.
    current_stmt_span: Option<Span>,
}

pub(super) fn binding_pattern_span(arm: &SwitchArm) -> Option<Span> {
    fn binds_variable(pat: &Pattern) -> bool {
        match pat {
            Pattern::Type { name, .. } => name.is_some(),
            Pattern::Record { components, .. } => components.iter().any(binds_variable),
            Pattern::Unnamed(_) => false,
        }
    }
    arm.labels.iter().find_map(|label| match label {
        SwitchLabel::Pattern(pat) if binds_variable(pat) => Some(pat.span()),
        _ => None,
    })
}

/// Infer the checked exceptions escaping a lambda using the same rules as
/// final flow analysis. The target type is provisional during inference, so
/// defer uncaught exceptions and leave diagnostics to the final pass.
pub(super) fn lambda_thrown_types(
    current_class: &str,
    arena: &AstArena,
    sema: &UnitSema,
    symbols: &SymbolTable,
    lint: &crate::options::LintOptions,
    body: &LambdaBody,
) -> Vec<Type> {
    let mut scratch = DiagnosticBag::new();
    let mut flow = FlowAnalyzer::new(
        current_class,
        arena,
        sema,
        symbols,
        lint,
        &mut scratch,
        vec![],
    );
    flow.exc_scopes.push(ExceptionScope::Deferred {
        throws: Vec::new(),
        ctor_returns: Vec::new(),
    });
    match body {
        LambdaBody::Expr(e) => flow.check_expr(*e),
        LambdaBody::Block(b) => {
            flow.check_block(b, true);
        }
    }
    let mut result = Vec::new();
    if let Some(ExceptionScope::Deferred { throws, .. }) = flow.exc_scopes.pop() {
        for (ty, _, _) in throws {
            if !result.contains(&ty) {
                result.push(ty);
            }
        }
    }
    result
}

impl<'a> FlowAnalyzer<'a> {
    fn new(
        current_class: &str,
        arena: &'a AstArena,
        sema: &'a UnitSema,
        symbols: &'a SymbolTable,
        lint: &'a crate::options::LintOptions,
        diagnostics: &'a mut DiagnosticBag,
        allowed_throws: Vec<Type>,
    ) -> Self {
        Self {
            current_class: current_class.to_string(),
            arena,
            sema,
            symbols,
            lint,
            diagnostics,
            vars: Vec::new(),
            locals_by_span: AHashMap::new(),
            fields_by_span: AHashMap::new(),
            da: VarSet::empty(),
            du: VarSet::empty(),
            scope_depth: 0,
            guard_var_limit: None,
            inner_capture_kind: CaptureKind::Lambda,
            flow_targets: Vec::new(),
            pending_label: None,
            exc_scopes: vec![ExceptionScope::Boundary {
                allowed: allowed_throws,
                propagate_to_parent: false,
                is_lambda: false,
                enclosing_span: None,
            }],
            catch_precise_throws: AHashMap::new(),
            try_written_stack: Vec::new(),
            reachable_writes: None,
            reported_already_assigned: VarSet::empty(),
            pending_inst_init: None,
            reported_uninit: AHashSet::new(),
            ctor_blank_finals: Vec::new(),
            suppressed_warnings: Vec::new(),
            saw_error_stmt: false,
            throws_insert: None,
            enclosing_method_span: None,
            current_stmt_span: None,
        }
    }

    /// Compute the common `(prologue_da, prologue_du)` at `super(...)` across all non-delegating
    /// constructors (JEP 513 / JLS §16.9). Delegating constructors (`this(...)`) do not execute
    /// instance initializers and are skipped.
    fn prologue_state(
        &self,
        members: &[MemberDecl],
        fields: impl Iterator<Item = (usize, (Symbol, Span))> + Clone,
    ) -> (VarSet, VarSet) {
        let field_count = fields.clone().count();
        if field_count == 0 {
            return (VarSet::empty(), VarSet::empty());
        }
        let mut all_fields = VarSet::empty();
        for idx in 0..field_count {
            all_fields.insert(idx);
        }
        let mut common_da = None;
        let mut common_du = None;
        for member in members {
            let MemberDecl::Constructor(ctor) = member else {
                continue;
            };
            let body = self.arena.stmt_list(ctor.body.stmts);
            let Some((index, call)) = body.iter().enumerate().find_map(|(i, &id)| {
                if let Stmt::ExplicitConstructorCall(call) = self.arena.stmt(id) {
                    Some((i, call))
                } else {
                    None
                }
            }) else {
                intersect_opt(&mut common_da, &VarSet::empty());
                intersect_opt(&mut common_du, &all_fields);
                continue;
            };
            if !call.is_super {
                continue;
            }
            if index == 0 && call.args.is_empty() && call.qualifier.is_none() {
                intersect_opt(&mut common_da, &VarSet::empty());
                intersect_opt(&mut common_du, &all_fields);
                continue;
            }
            let mut diagnostics = DiagnosticBag::new();
            let mut pass = FlowAnalyzer::new(
                &self.current_class,
                self.arena,
                self.sema,
                self.symbols,
                self.lint,
                &mut diagnostics,
                Vec::new(),
            );
            for (_, (name, span)) in fields.clone() {
                pass.declare_var(name, span, true, true, true, false);
            }
            for p in &ctor.params {
                pass.declare_var(
                    p.name.name,
                    p.name.span,
                    p.modifiers.flags.contains(ModifierFlags::FINAL),
                    false,
                    false,
                    true,
                );
            }
            for &stmt in body.iter().take(index + 1) {
                if !pass.check_stmt_id(stmt) {
                    break;
                }
            }
            intersect_opt(&mut common_da, &pass.da);
            intersect_opt(&mut common_du, &pass.du);
        }
        let mut assigned = VarSet::empty();
        let mut unassigned = VarSet::empty();
        for (idx, (id, _)) in fields.enumerate() {
            if common_da.as_ref().is_some_and(|s| s.contains(idx)) {
                assigned.insert(id);
            }
            if common_du.as_ref().is_none_or(|s| s.contains(idx)) {
                unassigned.insert(id);
            }
        }
        (assigned, unassigned)
    }

    fn apply_inst_init(&mut self, init: PendingInstInit, super_span: Span) {
        let var_count = self.vars.len();
        for (idx, id, name, field_span) in init.fields {
            if init.written.contains(idx)
                && !self.du.contains(id)
                && !init.already_reported.contains(idx)
            {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::FLOW,
                    super_span,
                    format!("variable {name} might already have been assigned"),
                )
                .with_help(format!(
                    "avoid assigning `final` field `{name}` in both the constructor prologue and an instance initializer"
                ));
                if !field_span.file.is_synthetic() && field_span != super_span {
                    diag = diag.with_label(Label::secondary(field_span, "declared `final` here"));
                }
                self.diagnostics.push(diag);
            }
            if init.da.contains(idx) {
                self.da.insert(id);
            }
            if !init.du.contains(idx) {
                self.du.remove(id, var_count);
            }
        }
    }

    fn with_enclosing_span(mut self, span: Span) -> Self {
        if let Some(ExceptionScope::Boundary { enclosing_span, .. }) = self.exc_scopes.first_mut() {
            *enclosing_span = Some(span);
        }
        self
    }

    fn with_throws_insert(mut self, span: Span, has_throws: bool) -> Self {
        self.throws_insert = Some((span, has_throws));
        self
    }

    fn with_enclosing_method(mut self, span: Span) -> Self {
        self.enclosing_method_span = Some(span);
        self
    }

    fn is_lint_active(&self, category: &str) -> bool {
        self.lint.is_enabled(category)
            && !self
                .suppressed_warnings
                .iter()
                .any(|set| set.contains("all") || set.contains(category))
    }

    fn push_suppress_annotations(&mut self, anns: &[crate::ast::Annotation]) -> bool {
        let set = collect_suppress_warnings(self.arena, anns);
        if set.is_empty() {
            false
        } else {
            self.suppressed_warnings.push(set);
            true
        }
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "Internal variable tracking descriptor for finality, field, and initialization state"
    )]
    fn declare_var(
        &mut self,
        name: Symbol,
        decl_span: Span,
        _is_final: bool,
        is_blank_final: bool,
        is_field: bool,
        initialized: bool,
    ) -> usize {
        let by_span = if is_field {
            &mut self.fields_by_span
        } else {
            &mut self.locals_by_span
        };
        if let Some(&existing) = by_span.get(&decl_span) {
            let var_count = self.vars.len();
            if initialized {
                self.da.insert(existing);
                self.du.remove(existing, var_count);
            } else {
                self.da.remove(existing, var_count);
                self.du.insert(existing);
            }
            return existing;
        }
        let id = self.vars.len();
        self.vars.push(TrackedVar {
            name,
            decl_span,
            is_blank_final,
            is_field,
            scope_depth: self.scope_depth,
            mutated_non_ef: false,
            mutated_span: None,
            first_assign_span: None,
            captures: Vec::new(),
        });
        by_span.insert(decl_span, id);
        let var_count = self.vars.len();
        if initialized {
            self.da.insert(id);
            self.du.remove(id, var_count);
        } else {
            self.da.remove(id, var_count);
            self.du.insert(id);
        }
        id
    }

    fn verify_effectively_final_captures(&mut self) {
        for var in &self.vars {
            if var.is_field || !var.mutated_non_ef || var.captures.is_empty() {
                continue;
            }
            let mut seen_spans: AHashSet<Span> = AHashSet::new();
            for &(span, kind) in &var.captures {
                if !seen_spans.insert(span) {
                    continue;
                }
                let msg = match kind {
                    CaptureKind::Lambda => {
                        "local variables referenced from a lambda expression must be final or effectively final"
                            .to_string()
                    }
                    CaptureKind::InnerClass => {
                        "local variables referenced from an inner class must be final or effectively final"
                            .to_string()
                    }
                    CaptureKind::Guard => "local variables referenced from a guard must be final or effectively final".to_string(),
                    CaptureKind::TryResource => format!(
                        "variable {} used as a try-with-resources resource neither final nor effectively final",
                        var.name
                    ),
                };
                let mut diag = Diagnostic::error(DiagnosticCode::NOT_EFFECTIVELY_FINAL, span, msg)
                    .with_detail_info(crate::diagnostic::DiagnosticDetail::NotEffectivelyFinal {
                        var_name: var.name.to_string(),
                        decl_span: var.decl_span,
                    })
                    .with_help(
                    format!(
                        "avoid reassigning `{}` after initialization, or copy it into a separate `final` variable before capturing it",
                        var.name
                    ),
                );
                if kind == CaptureKind::TryResource {
                    diag = diag.with_ide_message(format!(
                        "variable `{}` used as a try-with-resources resource must be final or effectively final",
                        var.name
                    ));
                }
                if !var.decl_span.file.is_synthetic() && var.decl_span != span {
                    diag =
                        diag.with_label(Label::secondary(var.decl_span, "variable declared here"));
                }
                if let Some(mut_span) = var.mutated_span
                    && !mut_span.file.is_synthetic()
                    && mut_span != span
                {
                    diag = diag.with_label(Label::secondary(
                        mut_span,
                        format!("variable `{}` is mutated here", var.name),
                    ));
                }
                self.diagnostics.push(diag);
            }
        }
    }

    fn record_var_write(&mut self, id: usize) {
        for written in &mut self.try_written_stack {
            written.insert(id);
        }
        if !self.da.is_top()
            && let Some(written) = &mut self.reachable_writes
        {
            written.insert(id);
        }
    }

    // A return exits only if each enclosing finally completes normally. A nested
    // constructor has its own boundary, even when declared inside an outer try.
    fn check_ctor_return(&mut self, span: Span, da: VarSet) {
        for scope in self.exc_scopes.iter_mut().rev() {
            match scope {
                ExceptionScope::Deferred { ctor_returns, .. } => {
                    ctor_returns.push((span, da));
                    return;
                }
                ExceptionScope::Boundary { .. } => break,
                ExceptionScope::TryCatch { .. } => {}
            }
        }
        for (id, name, field_span) in &self.ctor_blank_finals {
            if !da.contains(*id) {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::FLOW,
                    span,
                    format!("variable {name} might not have been initialized"),
                )
                .with_help(format!(
                    "assign `final` field `{name}` before returning from this constructor, or initialize it at its declaration"
                ));
                if !field_span.file.is_synthetic() && *field_span != span {
                    diag = diag.with_label(Label::secondary(
                        *field_span,
                        "declared `final` here without an initializer",
                    ));
                }
                self.diagnostics.push(diag);
            }
        }
    }

    fn record_thrown_exception(&mut self, exc_ty: &Type, span: Span) {
        self.record_thrown_exception_with_origin(exc_ty, span, None);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Checked exception propagation handles deferred scopes, try/catch matching, method/constructor throws quick-fixes, and wrap-in-try/catch suggestions"
    )]
    fn record_thrown_exception_with_origin(
        &mut self,
        exc_ty: &Type,
        span: Span,
        origin: Option<String>,
    ) {
        if !is_checked_exception(self.symbols, exc_ty) {
            return;
        }
        for scope in self.exc_scopes.iter_mut().rev() {
            match scope {
                ExceptionScope::Deferred { throws, .. } => {
                    throws.push((exc_ty.clone(), span, origin));
                    return;
                }
                ExceptionScope::TryCatch {
                    caught,
                    thrown_in_try,
                } => {
                    if !thrown_in_try.contains(exc_ty) {
                        thrown_in_try.push(exc_ty.clone());
                    }
                    if is_exception_covered(self.symbols, exc_ty, caught) {
                        return;
                    }
                }
                ExceptionScope::Boundary {
                    allowed,
                    propagate_to_parent,
                    is_lambda,
                    enclosing_span,
                } => {
                    if is_exception_covered(self.symbols, exc_ty, allowed) {
                        return;
                    }
                    if *propagate_to_parent {
                        continue;
                    }
                    let help = if *is_lambda {
                        format!(
                            "catch `{exc_ty}` inside the lambda body with a `try`/`catch` block, or use a functional interface whose method declares `throws {exc_ty}`"
                        )
                    } else {
                        format!(
                            "catch `{exc_ty}` in a `try`/`catch` block or declare `throws {exc_ty}` on the enclosing method or constructor"
                        )
                    };
                    let exc_str = exc_ty.to_string();
                    let short_exc = short_exception_name(self.symbols, span.file, &exc_str);
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::UNHANDLED_EXCEPTION,
                        span,
                        format!(
                            "unreported exception {exc_str}; must be caught or declared to be thrown"
                        ),
                    )
                    .with_detail_info(crate::diagnostic::DiagnosticDetail::UnhandledException {
                        exception: exc_str.clone(),
                        in_lambda: *is_lambda,
                    })
                    .with_help(help);
                    let can_add_throws = self.enclosing_method_span.is_none_or(|m_span| {
                        override_allows_checked_exception(
                            self.symbols,
                            &self.current_class,
                            m_span,
                            exc_ty,
                        )
                    });
                    if !*is_lambda
                        && can_add_throws
                        && let Some((ins_span, has_throws)) = self.throws_insert
                        && !ins_span.file.is_synthetic()
                    {
                        let replacement = if has_throws {
                            format!(", {short_exc}")
                        } else {
                            format!("throws {short_exc} ")
                        };
                        diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                            ins_span,
                            replacement,
                            format!("add `throws {short_exc}` to declaration"),
                            crate::diagnostic::Applicability::MachineApplicable,
                        ));
                    }
                    if let Some(stmt_span) = self.current_stmt_span
                        && !stmt_span.file.is_synthetic()
                        && stmt_span.file == span.file
                        && stmt_span.range.end > stmt_span.range.start
                    {
                        let start_ins = Span::new(
                            stmt_span.file,
                            crate::span::TextRange::new(
                                stmt_span.range.start,
                                stmt_span.range.start,
                            ),
                        );
                        let end_ins = Span::new(
                            stmt_span.file,
                            crate::span::TextRange::new(stmt_span.range.end, stmt_span.range.end),
                        );
                        let catch_var = ["e", "ex", "exc", "e1", "e2", "e3"]
                            .into_iter()
                            .find(|cand| !self.vars.iter().any(|v| v.name.as_str() == *cand))
                            .unwrap_or("ex_");
                        if let Some(sugg) = crate::diagnostic::Suggestion::multi(
                            vec![
                                crate::diagnostic::SuggestionEdit::new(start_ins, "try { "),
                                crate::diagnostic::SuggestionEdit::new(
                                    end_ins,
                                    format!(
                                        " }} catch ({short_exc} {catch_var}) {{ throw new RuntimeException({catch_var}); }}"
                                    ),
                                ),
                            ],
                            format!("surround with `try`/`catch ({short_exc})`"),
                            crate::diagnostic::Applicability::HasPlaceholders,
                        ) {
                            diag = diag.with_suggestion(sugg);
                        }
                    }
                    if let Some(note) = origin {
                        diag = diag.with_note(note);
                    }
                    if !*is_lambda
                        && let Some(enc_span) = *enclosing_span
                        && !enc_span.file.is_synthetic()
                        && enc_span != span
                    {
                        diag = diag.with_label(Label::secondary(
                            enc_span,
                            format!("enclosing declaration does not declare `throws {exc_str}`"),
                        ));
                    }
                    self.diagnostics.push(diag);
                    return;
                }
            }
        }
    }

    /// Snapshot mutable analyzer state before a speculative loop Pass 1 so we can cleanly roll
    /// back and re-run Pass 2 if any variable's DU state is invalidated on the loop back-edge.
    fn snapshot_loop_state(&self) -> LoopSnapshot {
        let diag_len = self.diagnostics.items().len();
        let var_state = self
            .vars
            .iter()
            .map(|v| {
                (
                    v.mutated_non_ef,
                    v.mutated_span,
                    v.first_assign_span,
                    v.captures.len(),
                )
            })
            .collect();
        let exc_state = self
            .exc_scopes
            .iter()
            .map(|scope| match scope {
                ExceptionScope::Deferred {
                    throws,
                    ctor_returns,
                } => ExcScopeSnapshot::Deferred {
                    throws_len: throws.len(),
                    ctor_returns_len: ctor_returns.len(),
                },
                ExceptionScope::TryCatch { thrown_in_try, .. } => ExcScopeSnapshot::TryCatch {
                    thrown_len: thrown_in_try.len(),
                },
                ExceptionScope::Boundary { .. } => ExcScopeSnapshot::Boundary,
            })
            .collect();
        LoopSnapshot {
            diag_len,
            var_state,
            exc_state,
        }
    }

    fn restore_loop_state(&mut self, snap: LoopSnapshot) {
        self.diagnostics.truncate(snap.diag_len);
        for (v, (mutated, mut_span, first_span, cap_len)) in
            self.vars.iter_mut().zip(snap.var_state)
        {
            v.mutated_non_ef = mutated;
            v.mutated_span = mut_span;
            v.first_assign_span = first_span;
            v.captures.truncate(cap_len);
        }
        for (scope, exc_snap) in self.exc_scopes.iter_mut().zip(snap.exc_state) {
            match (scope, exc_snap) {
                (
                    ExceptionScope::Deferred {
                        throws,
                        ctor_returns,
                    },
                    ExcScopeSnapshot::Deferred {
                        throws_len,
                        ctor_returns_len,
                    },
                ) => {
                    throws.truncate(throws_len);
                    ctor_returns.truncate(ctor_returns_len);
                }
                (
                    ExceptionScope::TryCatch { thrown_in_try, .. },
                    ExcScopeSnapshot::TryCatch { thrown_len },
                ) => {
                    thrown_in_try.truncate(thrown_len);
                }
                _ => {}
            }
        }
        // Clear reported_uninit so Pass 2 can still report any real uninitialized reads accurately.
        self.reported_uninit.clear();
    }

    /// Analyze a block and return `true` if control can complete normally past the end of `block`.
    fn check_block(&mut self, block: &Block, reachable: bool) -> bool {
        let mut alive = reachable;
        let mut reported_unreachable = false;
        let mut last_diverging_span: Option<Span> = None;
        for &stmt_id in self.arena.stmt_list(block.stmts) {
            if !alive {
                if !reported_unreachable {
                    let stmt_span = self.arena.stmt_span(stmt_id);
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::UNREACHABLE_STATEMENT,
                        stmt_span,
                        "unreachable statement",
                    )
                    .with_help(
                        "remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop",
                    );
                    if !stmt_span.file.is_synthetic() {
                        diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                            stmt_span,
                            "",
                            "remove unreachable statement",
                            crate::diagnostic::Applicability::MaybeIncorrect,
                        ));
                    }
                    if let Some(div_span) = last_diverging_span
                        && !div_span.file.is_synthetic()
                        && div_span != stmt_span
                    {
                        diag = diag.with_label(Label::secondary(
                            div_span,
                            "any code following this statement is unreachable",
                        ));
                    }
                    self.diagnostics.push(diag);
                    reported_unreachable = true;
                }
                continue;
            }
            alive = self.check_stmt_id(stmt_id);
            if !alive {
                last_diverging_span = Some(self.arena.stmt_span(stmt_id));
            }
        }
        alive
    }

    fn check_stmt_id(&mut self, stmt_id: StmtId) -> bool {
        let stmt = self.arena.stmt(stmt_id);
        let prev_stmt = self.current_stmt_span;
        match stmt {
            Stmt::Block(_) => {}
            // Explicit constructor calls (`super(...)`/`this(...)`) cannot be wrapped in `try`,
            // and wrapping a `LocalVar` declaration would put the variable out of scope for later lines.
            Stmt::ExplicitConstructorCall(_) | Stmt::LocalVar(_, _) => {
                self.current_stmt_span = None;
            }
            _ => {
                self.current_stmt_span = Some(stmt.span());
            }
        }
        let alive = self.check_stmt(stmt);
        self.current_stmt_span = prev_stmt;
        alive
    }

    /// Analyze a reachable statement and return `true` if it can complete normally.
    fn check_stmt(&mut self, stmt: &Stmt) -> bool {
        crate::grow_stack(|| self.check_stmt_inner(stmt))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "JLS §14.22 reachability, §16 DA/DU, and §11.2 exception flow cover every Java statement"
    )]
    fn check_stmt_inner(&mut self, stmt: &Stmt) -> bool {
        let my_label = self.pending_label.take();
        match stmt {
            Stmt::Block(b) => self.check_block(b, true),
            Stmt::Empty(_) => true,
            Stmt::Error(_) => {
                self.saw_error_stmt = true;
                true
            }
            Stmt::LocalType(decl) => {
                self.check_local_type_flow(decl, None);
                true
            }
            Stmt::Assert { cond, message, .. } => {
                let da_before = self.da.clone();
                let mut du_before = self.du.clone();
                let c = self.check_bool_expr(*cond);
                if let Some(msg) = *message {
                    self.da = c.da_false;
                    self.du = c.du_false;
                    self.check_expr(msg);
                }
                // JLS §16.2.8: assertions may be disabled at runtime, so DA is unchanged,
                // while DU is intersected with DU-when-true.
                self.da = da_before;
                du_before.intersect_with(&c.du_true);
                self.du = du_before;
                true
            }
            Stmt::ExplicitConstructorCall(c) => {
                if let Some(q) = c.qualifier {
                    self.check_expr(q);
                }
                for &a in self.arena.expr_list(c.args) {
                    self.check_expr(a);
                }
                if let Some(throws) = self.sema.ctor_call_throws.get(&stmt.span()) {
                    for ex in throws {
                        self.record_thrown_exception(ex, stmt.span());
                    }
                }
                if c.is_super
                    && let Some(init) = self.pending_inst_init.take()
                {
                    self.apply_inst_init(init, stmt.span());
                }
                true
            }
            Stmt::LocalVar(id, _) => {
                self.check_local_declaration(self.arena.local_var(*id));
                true
            }
            Stmt::Expr(expr, _) => {
                self.check_expr(*expr);
                true
            }
            Stmt::Return { value, span } => {
                if let Some(v) = *value {
                    self.check_expr(v);
                }
                if !self.ctor_blank_finals.is_empty() {
                    self.check_ctor_return(*span, self.da.clone());
                }
                self.da = VarSet::Top;
                self.du = VarSet::Top;
                false
            }
            Stmt::Throw { value, span } => {
                self.check_expr(*value);
                self.check_throw_expr(*value, *span);
                self.da = VarSet::Top;
                self.du = VarSet::Top;
                false
            }
            Stmt::Yield { value, .. } => {
                let result = self.check_bool_expr(*value);
                if let Some(target) = self
                    .flow_targets
                    .iter_mut()
                    .rev()
                    .find(|t| t.is_switch_expr)
                {
                    target.record_yield(result);
                }
                self.da = VarSet::Top;
                self.du = VarSet::Top;
                false
            }
            Stmt::Break { label, .. } => {
                let target = if let Some(lbl) = label {
                    self.flow_targets
                        .iter_mut()
                        .rev()
                        .find(|t| t.label.as_deref() == Some(lbl.name.as_str()))
                } else {
                    self.flow_targets
                        .iter_mut()
                        .rev()
                        .find(|t| t.is_loop || (t.is_switch && !t.is_switch_expr))
                };
                if let Some(t) = target {
                    intersect_opt(&mut t.break_da, &self.da);
                    intersect_opt(&mut t.break_du, &self.du);
                }
                self.da = VarSet::Top;
                self.du = VarSet::Top;
                false
            }
            Stmt::Continue { label, .. } => {
                let target = if let Some(lbl) = label {
                    self.flow_targets
                        .iter_mut()
                        .rev()
                        .find(|t| t.is_loop && t.label.as_deref() == Some(lbl.name.as_str()))
                } else {
                    self.flow_targets.iter_mut().rev().find(|t| t.is_loop)
                };
                if let Some(t) = target {
                    intersect_opt(&mut t.continue_da, &self.da);
                    intersect_opt(&mut t.continue_du, &self.du);
                }
                self.da = VarSet::Top;
                self.du = VarSet::Top;
                false
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let c = self.check_bool_expr(*cond);
                self.da = c.da_true;
                self.du = c.du_true;
                let then_alive = self.check_stmt_id(*then_branch);
                let then_da = self.da.clone();
                let then_du = self.du.clone();

                self.da = c.da_false;
                self.du = c.du_false;
                if let Some(eb) = *else_branch {
                    let else_alive = self.check_stmt_id(eb);
                    match (then_alive, else_alive) {
                        (true, true) => {
                            self.da.intersect_with(&then_da);
                            self.du.intersect_with(&then_du);
                            true
                        }
                        (true, false) => {
                            self.da = then_da;
                            self.du = then_du;
                            true
                        }
                        (false, true) => true,
                        (false, false) => {
                            self.da = VarSet::Top;
                            self.du = VarSet::Top;
                            false
                        }
                    }
                } else {
                    if then_alive {
                        self.da.intersect_with(&then_da);
                        self.du.intersect_with(&then_du);
                    }
                    true
                }
            }
            Stmt::While { cond, body, .. } => {
                let const_cond = self.const_bool(*cond);
                if const_cond == Some(false) {
                    let _ = self.check_bool_expr(*cond);
                    let body_span = self.arena.stmt_span(*body);
                    let cond_span = self.arena.expr_span(*cond);
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::REACHABILITY,
                        body_span,
                        "unreachable statement",
                    )
                    .with_help(
                        "the loop condition is a compile-time `false` constant, so the body can never execute",
                    );
                    if !cond_span.file.is_synthetic() && cond_span != body_span {
                        diag = diag
                            .with_label(Label::secondary(cond_span, "condition is always `false`"));
                    }
                    self.diagnostics.push(diag);
                    return true;
                }
                let entry_da = self.da.clone();
                let entry_du = self.du.clone();
                let entry_var_limit = self.vars.len();
                let snap = self.snapshot_loop_state();

                let (c, target, du_back) = self.run_while_pass(my_label, *cond, *body);
                let (c, target) = if entry_du.is_subset_of(&du_back, entry_var_limit) {
                    (c, target)
                } else {
                    self.restore_loop_state(snap);
                    self.da = entry_da;
                    self.du = entry_du;
                    self.du.intersect_with(&du_back);
                    let (c2, t2, _) = self.run_while_pass(my_label, *cond, *body);
                    (c2, t2)
                };

                let has_break = target.break_da.is_some();
                self.da = c.da_false;
                self.du = c.du_false;
                if let Some(bda) = target.break_da {
                    self.da.intersect_with(&bda);
                }
                if let Some(bdu) = target.break_du {
                    self.du.intersect_with(&bdu);
                }
                if const_cond == Some(true) {
                    if !has_break {
                        self.da = VarSet::Top;
                        self.du = VarSet::Top;
                    }
                    has_break
                } else {
                    true
                }
            }
            Stmt::DoWhile { body, cond, .. } => {
                let entry_da = self.da.clone();
                let entry_du = self.du.clone();
                let entry_var_limit = self.vars.len();
                let snap = self.snapshot_loop_state();

                let (cond_res, target, du_back) = self.run_do_while_pass(my_label, *body, *cond);
                let (cond_res, target) = if entry_du.is_subset_of(&du_back, entry_var_limit) {
                    (cond_res, target)
                } else {
                    self.restore_loop_state(snap);
                    self.da = entry_da;
                    self.du = entry_du;
                    self.du.intersect_with(&du_back);
                    let (cr2, t2, _) = self.run_do_while_pass(my_label, *body, *cond);
                    (cr2, t2)
                };

                let has_break = target.break_da.is_some();
                let cond_unreached = cond_res.is_none();
                if let Some(c) = cond_res {
                    self.da = c.da_false;
                    self.du = c.du_false;
                } else {
                    self.da = VarSet::Top;
                    self.du = VarSet::Top;
                }
                if let Some(bda) = target.break_da {
                    self.da.intersect_with(&bda);
                }
                if let Some(bdu) = target.break_du {
                    self.du.intersect_with(&bdu);
                }
                if cond_unreached || self.const_bool(*cond) == Some(true) {
                    if !has_break {
                        self.da = VarSet::Top;
                        self.du = VarSet::Top;
                    }
                    has_break
                } else {
                    true
                }
            }
            Stmt::For(f) => {
                if let Some(fi) = &f.init {
                    match fi {
                        ForInit::LocalVar(v) => self.check_local_declaration(v),
                        ForInit::Exprs(es) => {
                            for &e in self.arena.expr_list(*es) {
                                self.check_expr(e);
                            }
                        }
                    }
                }
                let const_cond = f.cond.and_then(|c| self.const_bool(c));
                if const_cond == Some(false) {
                    if let Some(c) = f.cond {
                        let _ = self.check_bool_expr(c);
                    }
                    let body_span = self.arena.stmt_span(f.body);
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::REACHABILITY,
                        body_span,
                        "unreachable statement",
                    )
                    .with_help(
                        "the `for` loop condition is a compile-time `false` constant, so the body can never execute",
                    );
                    if let Some(c) = f.cond {
                        let cond_span = self.arena.expr_span(c);
                        if !cond_span.file.is_synthetic() && cond_span != body_span {
                            diag = diag.with_label(Label::secondary(
                                cond_span,
                                "condition is always `false`",
                            ));
                        }
                    }
                    self.diagnostics.push(diag);
                    return true;
                }
                let entry_da = self.da.clone();
                let entry_du = self.du.clone();
                let entry_var_limit = self.vars.len();
                let snap = self.snapshot_loop_state();
                let update = self.arena.expr_list(f.update);

                let (exit_normal, target, du_back) =
                    self.run_for_pass(my_label, f.cond, update, f.body);
                let (exit_normal, target) = if entry_du.is_subset_of(&du_back, entry_var_limit) {
                    (exit_normal, target)
                } else {
                    self.restore_loop_state(snap);
                    self.da = entry_da;
                    self.du = entry_du;
                    self.du.intersect_with(&du_back);
                    let (en2, t2, _) = self.run_for_pass(my_label, f.cond, update, f.body);
                    (en2, t2)
                };

                let has_break = target.break_da.is_some();
                self.da = exit_normal.0;
                self.du = exit_normal.1;
                if let Some(bda) = target.break_da {
                    self.da.intersect_with(&bda);
                }
                if let Some(bdu) = target.break_du {
                    self.du.intersect_with(&bdu);
                }
                if f.cond.is_none() || const_cond == Some(true) {
                    if !has_break {
                        self.da = VarSet::Top;
                        self.du = VarSet::Top;
                    }
                    has_break
                } else {
                    true
                }
            }
            Stmt::EnhancedFor(ef) => {
                self.check_expr(ef.iterable);
                let after_iter_da = self.da.clone();
                let after_iter_du = self.du.clone();
                let entry_var_limit = self.vars.len();
                let snap = self.snapshot_loop_state();

                let is_final = ef.modifiers.flags.contains(ModifierFlags::FINAL);
                let (target, du_back) =
                    self.run_enhanced_for_pass(my_label, &ef.name, is_final, ef.body);
                let target = if after_iter_du.is_subset_of(&du_back, entry_var_limit) {
                    target
                } else {
                    self.restore_loop_state(snap);
                    self.da = after_iter_da.clone();
                    self.du = after_iter_du.clone();
                    self.du.intersect_with(&du_back);
                    let (t2, _) = self.run_enhanced_for_pass(my_label, &ef.name, is_final, ef.body);
                    t2
                };

                // Enhanced-for may execute 0 times, so DA is `after_iter_da`,
                // while DU is intersected with all exit paths.
                self.da = after_iter_da;
                self.du = after_iter_du;
                self.du.intersect_with(&du_back);
                if let Some(bdu) = target.break_du {
                    self.du.intersect_with(&bdu);
                }
                true
            }
            Stmt::Synchronized(s) => {
                self.check_expr(s.expr);
                self.check_block(&s.body, true)
            }
            Stmt::Try(t) => {
                let da_before_try = self.da.clone();
                let du_before_try = self.du.clone();

                // JLS §16.2.15: intercept abrupt transfers (`break`/`continue`/`yield`) from
                // `try`/`catch` targeting enclosing loops/switches so `finally`'s DA/DU is merged
                // through them (or discarded if `finally` cannot complete normally).
                let saved_transfers: Vec<_> = if t.finally.is_some() {
                    self.flow_targets
                        .iter_mut()
                        .map(|t| {
                            (
                                t.break_da.take(),
                                t.break_du.take(),
                                t.continue_da.take(),
                                t.continue_du.take(),
                                t.yields.take(),
                            )
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let outer_target_len = saved_transfers.len();

                if t.finally.is_some() {
                    self.exc_scopes.push(ExceptionScope::Deferred {
                        throws: Vec::new(),
                        ctor_returns: Vec::new(),
                    });
                }
                // Collect caught exception types for this try statement.
                let mut all_caught: Vec<Type> = Vec::new();
                for c in &t.catches {
                    if let Some(alts) = self.sema.catch_alt_types.get(&c.span) {
                        all_caught.extend(alts.iter().cloned());
                    }
                }
                self.exc_scopes.push(ExceptionScope::TryCatch {
                    caught: all_caught,
                    thrown_in_try: Vec::new(),
                });
                self.try_written_stack.push(VarSet::empty());
                let prev_saw_error = self.saw_error_stmt;
                self.saw_error_stmt = false;

                // Check resources inside the `TryCatch` scope so both initializers and `close()`
                // exceptions can be caught by this `try`'s `catch` clauses (JLS §14.20.3).
                for res in &t.resources {
                    match res {
                        TryResource::VarDecl { name, init, .. } => {
                            let id =
                                self.declare_var(name.name, name.span, true, false, false, false);
                            self.check_expr(*init);
                            self.da.insert(id);
                            self.du.remove(id, self.vars.len());
                            if let Some(res_ty) = self.sema.get_local_decl_type(name.span).cloned()
                            {
                                self.check_resource_close_throws(&res_ty, name.span);
                            }
                        }
                        TryResource::Expr(expr) => {
                            self.check_expr(*expr);
                            self.check_try_resource_expr_finality(*expr);
                            let res_ty = self.sema.get_type(*expr).clone();
                            self.check_resource_close_throws(&res_ty, self.arena.expr_span(*expr));
                        }
                    }
                }

                let try_alive = self.check_block(&t.body, true);
                let try_had_error = self.saw_error_stmt;
                self.saw_error_stmt = prev_saw_error || try_had_error;
                let try_da = self.da.clone();
                let try_du = self.du.clone();

                let written_in_try = self.try_written_stack.pop().unwrap_or_else(VarSet::empty);
                let thrown_in_try = match self.exc_scopes.pop() {
                    Some(ExceptionScope::TryCatch { thrown_in_try, .. }) => thrown_in_try,
                    _ => Vec::new(),
                };

                // Propagate `written_in_try` to any outer enclosing `try`.
                if let Some(outer_written) = self.try_written_stack.last_mut() {
                    outer_written.union_with(&written_in_try);
                }

                // DU entering each catch clause: variables DU before try AND not assigned in try.
                let mut du_for_catch = du_before_try.clone();
                let var_count = self.vars.len();
                for id in 0..var_count {
                    if written_in_try.contains(id) {
                        du_for_catch.remove(id, var_count);
                    }
                }

                let mut any_alive = try_alive;
                let mut tc_da = if try_alive { try_da } else { VarSet::Top };
                let mut tc_du = if try_alive { try_du } else { VarSet::Top };
                let mut written_in_try_or_catches = written_in_try;

                // JLS §11.2.2 precise rethrow: track exceptions already handled by earlier catches.
                let mut earlier_caught: Vec<(Type, Span)> = Vec::new();
                for c in &t.catches {
                    self.da = da_before_try.clone();
                    self.du = du_for_catch.clone();
                    let is_multi_catch = matches!(c.ty, TypeRef::Union(..));
                    let is_final =
                        is_multi_catch || c.modifiers.flags.contains(ModifierFlags::FINAL);
                    self.declare_var(c.name.name, c.name.span, is_final, false, false, true);

                    // Compute precise rethrow types for this catch parameter.
                    let this_alts = self
                        .sema
                        .catch_alt_types
                        .get(&c.span)
                        .cloned()
                        .unwrap_or_default();
                    let earlier_types: Vec<Type> =
                        earlier_caught.iter().map(|(t, _)| t.clone()).collect();
                    for (i, alt) in this_alts.iter().enumerate() {
                        use crate::types::hierarchy::is_subtype;
                        if alt.is_error() {
                            continue;
                        }
                        if let Some(other) = this_alts.iter().take(i).find(|other| {
                            is_subtype(self.symbols, alt, other)
                                || is_subtype(self.symbols, other, alt)
                        }) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::EXCEPTION,
                                    c.ty.span(),
                                    "alternatives in a multi-catch statement cannot be related by subclassing",
                                )
                                .with_detail(format!("alternative {alt} is related to {other}"))
                                .with_help(
                                    "remove the more specific subclass from the multi-catch; the superclass already catches it",
                                ),
                            );
                        } else if let Some((prev_ty, prev_span)) =
                            earlier_caught.iter().find(|(prev, _)| {
                                is_exception_covered(self.symbols, alt, std::slice::from_ref(prev))
                            })
                        {
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::UNREACHABLE_CATCH,
                                c.ty.span(),
                                format!("exception {alt} has already been caught"),
                            )
                            .with_help(
                                "place more specific `catch` clauses before broader supertype `catch` clauses, or remove the duplicate",
                            );
                            if !c.span.file.is_synthetic() && !is_multi_catch {
                                diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                                    c.span,
                                    "",
                                    "remove redundant `catch` clause",
                                    crate::diagnostic::Applicability::MaybeIncorrect,
                                ));
                            }
                            if !prev_span.file.is_synthetic() && *prev_span != c.ty.span() {
                                diag = diag.with_label(Label::secondary(
                                    *prev_span,
                                    format!("previously caught by `{prev_ty}` here"),
                                ));
                            }
                            self.diagnostics.push(diag);
                        } else if !try_had_error
                            && is_checked_exception(self.symbols, alt)
                            && !is_subtype(
                                self.symbols,
                                &Type::class("java/lang/RuntimeException"),
                                alt,
                            )
                            && !thrown_in_try.iter().any(|ex| {
                                is_subtype(self.symbols, alt, ex)
                                    || is_subtype(self.symbols, ex, alt)
                            })
                        {
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::UNREACHABLE_CATCH,
                                c.ty.span(),
                                format!("exception {alt} is never thrown in body of corresponding try statement"),
                            )
                            .with_help(
                                "remove this `catch` clause if the `try` block cannot throw that checked exception",
                            );
                            if !c.span.file.is_synthetic()
                                && !is_multi_catch
                                && (t.catches.len() > 1
                                    || t.finally.is_some()
                                    || !t.resources.is_empty())
                            {
                                diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                                    c.span,
                                    "",
                                    "remove unreachable `catch` clause",
                                    crate::diagnostic::Applicability::MaybeIncorrect,
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                    }
                    if self.sema.precise_rethrow_params.contains(&c.name.span) {
                        let mut precise = Vec::new();
                        for ex in &thrown_in_try {
                            for alt in &this_alts {
                                use crate::types::hierarchy::is_subtype;
                                let overlap = if is_subtype(self.symbols, ex, alt) {
                                    ex
                                } else if is_subtype(self.symbols, alt, ex) {
                                    alt
                                } else {
                                    continue;
                                };
                                if !is_exception_covered(self.symbols, overlap, &earlier_types)
                                    && !precise.contains(overlap)
                                {
                                    precise.push(overlap.clone());
                                }
                            }
                        }
                        self.catch_precise_throws.insert(c.name.span, precise);
                    }
                    let catch_ty_span = c.ty.span();
                    for alt in this_alts {
                        earlier_caught.push((alt, catch_ty_span));
                    }

                    self.try_written_stack.push(VarSet::empty());
                    let c_alive = self.check_block(&c.body, true);
                    let c_written = self.try_written_stack.pop().unwrap_or_else(VarSet::empty);
                    written_in_try_or_catches.union_with(&c_written);
                    if let Some(outer_written) = self.try_written_stack.last_mut() {
                        outer_written.union_with(&c_written);
                    }
                    if c_alive {
                        any_alive = true;
                        tc_da.intersect_with(&self.da);
                        tc_du.intersect_with(&self.du);
                    }
                }

                if let Some(fin) = &t.finally {
                    // Extract abrupt transfers emitted inside `try`/`catch` targeting outer scopes.
                    let try_transfers: Vec<_> = self
                        .flow_targets
                        .iter_mut()
                        .take(outer_target_len)
                        .map(|t| {
                            (
                                t.break_da.take(),
                                t.break_du.take(),
                                t.continue_da.take(),
                                t.continue_du.take(),
                                t.yields.take(),
                            )
                        })
                        .collect();

                    // JLS §16.2.15: `finally` starts with `da_before_try` and DU excluding anything
                    // written in `try` or any `catch` block.
                    let mut du_for_fin = du_before_try;
                    let var_count = self.vars.len();
                    for id in 0..var_count {
                        if written_in_try_or_catches.contains(id) {
                            du_for_fin.remove(id, var_count);
                        }
                    }
                    self.da = da_before_try;
                    self.du = du_for_fin;
                    let (pending, ctor_returns) = match self.exc_scopes.pop() {
                        Some(ExceptionScope::Deferred {
                            throws,
                            ctor_returns,
                        }) => (throws, ctor_returns),
                        _ => (Vec::new(), Vec::new()),
                    };
                    let fin_alive = self.check_block(fin, true);
                    let fin_da = self.da.clone();
                    let fin_du = self.du.clone();

                    // Merge outer transfers: if `finally` completes normally, abrupt transfers from
                    // `try`/`catch` pass through `finally` (unioning `fin_da`, intersecting `fin_du`);
                    // otherwise `finally` discards them.
                    for (idx, saved) in saved_transfers.into_iter().enumerate() {
                        let Some(t) = self.flow_targets.get_mut(idx) else {
                            break;
                        };
                        if let Some(s) = saved.0 {
                            intersect_opt(&mut t.break_da, &s);
                        }
                        if let Some(s) = saved.1 {
                            intersect_opt(&mut t.break_du, &s);
                        }
                        if let Some(s) = saved.2 {
                            intersect_opt(&mut t.continue_da, &s);
                        }
                        if let Some(s) = saved.3 {
                            intersect_opt(&mut t.continue_du, &s);
                        }
                        if let Some(state) = saved.4 {
                            t.record_yield(*state);
                        }
                        if fin_alive && let Some(tr) = try_transfers.get(idx) {
                            if let Some(mut bda) = tr.0.clone() {
                                bda.union_with(&fin_da);
                                intersect_opt(&mut t.break_da, &bda);
                            }
                            if let Some(mut bdu) = tr.1.clone() {
                                bdu.intersect_with(&fin_du);
                                intersect_opt(&mut t.break_du, &bdu);
                            }
                            if let Some(mut cda) = tr.2.clone() {
                                cda.union_with(&fin_da);
                                intersect_opt(&mut t.continue_da, &cda);
                            }
                            if let Some(mut cdu) = tr.3.clone() {
                                cdu.intersect_with(&fin_du);
                                intersect_opt(&mut t.continue_du, &cdu);
                            }
                            if let Some(mut state) = tr.4.as_deref().cloned() {
                                if state.true_possible {
                                    state.da_true.union_with(&fin_da);
                                    state.du_true.intersect_with(&fin_du);
                                }
                                if state.false_possible {
                                    state.da_false.union_with(&fin_da);
                                    state.du_false.intersect_with(&fin_du);
                                }
                                t.record_yield(state);
                            }
                        }
                    }

                    if fin_alive {
                        for (span, mut da) in ctor_returns {
                            da.union_with(&fin_da);
                            self.check_ctor_return(span, da);
                        }
                        for (ty, span, origin) in pending {
                            self.record_thrown_exception_with_origin(&ty, span, origin);
                        }
                    }
                    if !fin_alive && self.is_lint_active("finally") {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                Some("finally"),
                                fin.span,
                                "finally clause cannot complete normally",
                            )
                            .with_help(
                                "avoid `return`, `throw`, `break`, or `continue` inside `finally`, as it discards exceptions and return values from the `try`/`catch` block",
                            ),
                        );
                    }
                    if any_alive && fin_alive {
                        // After try-catch-finally: DA = DA(try-catch) U DA(finally); DU = DU(finally) & DU(try-catch).
                        tc_da.union_with(&fin_da);
                        tc_du.intersect_with(&fin_du);
                        self.da = tc_da;
                        self.du = tc_du;
                        true
                    } else {
                        self.da = VarSet::Top;
                        self.du = VarSet::Top;
                        false
                    }
                } else if any_alive {
                    self.da = tc_da;
                    self.du = tc_du;
                    true
                } else {
                    self.da = VarSet::Top;
                    self.du = VarSet::Top;
                    false
                }
            }
            Stmt::Switch(sw) => self.check_switch_stmt(sw, my_label),
            Stmt::Labeled {
                label, stmt: inner, ..
            } => {
                let inner_is_loop_or_switch = matches!(
                    self.arena.stmt(*inner),
                    Stmt::While { .. }
                        | Stmt::DoWhile { .. }
                        | Stmt::For(_)
                        | Stmt::EnhancedFor(_)
                        | Stmt::Switch(_)
                );
                if inner_is_loop_or_switch {
                    self.pending_label = Some(label.name);
                    self.check_stmt_id(*inner)
                } else {
                    self.flow_targets
                        .push(FlowTarget::new(Some(label.name), false, false, false));
                    let alive = self.check_stmt_id(*inner);
                    let target = self.flow_targets.pop();
                    let mut has_break = false;
                    if let Some(t) = target {
                        has_break = t.break_da.is_some();
                        if let Some(bda) = t.break_da {
                            if alive {
                                self.da.intersect_with(&bda);
                            } else {
                                self.da = bda;
                            }
                        }
                        if let Some(bdu) = t.break_du {
                            if alive {
                                self.du.intersect_with(&bdu);
                            } else {
                                self.du = bdu;
                            }
                        }
                    }
                    alive || has_break
                }
            }
        }
    }

    fn run_while_pass(
        &mut self,
        label: Option<Symbol>,
        cond: ExprId,
        body: StmtId,
    ) -> (BoolState, FlowTarget, VarSet) {
        let c = self.check_bool_expr(cond);
        self.flow_targets
            .push(FlowTarget::new(label, true, false, false));
        self.da = c.da_true.clone();
        self.du = c.du_true.clone();
        let body_alive = self.check_stmt_id(body);
        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, true, false, false));
        let mut du_back = if body_alive {
            self.du.clone()
        } else {
            VarSet::Top
        };
        if let Some(cdu) = &target.continue_du {
            du_back.intersect_with(cdu);
        }
        (c, target, du_back)
    }

    fn run_do_while_pass(
        &mut self,
        label: Option<Symbol>,
        body: StmtId,
        cond: ExprId,
    ) -> (Option<BoolState>, FlowTarget, VarSet) {
        self.flow_targets
            .push(FlowTarget::new(label, true, false, false));
        let body_alive = self.check_stmt_id(body);
        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, true, false, false));
        let cond_reachable = body_alive || target.continue_da.is_some();
        if cond_reachable {
            if !body_alive {
                self.da = VarSet::Top;
                self.du = VarSet::Top;
            }
            if let Some(cda) = &target.continue_da {
                self.da.intersect_with(cda);
            }
            if let Some(cdu) = &target.continue_du {
                self.du.intersect_with(cdu);
            }
            let c = self.check_bool_expr(cond);
            let du_back = c.du_true.clone();
            (Some(c), target, du_back)
        } else {
            // Even when the condition is unreachable (e.g. `do { break; } while (cond);`),
            // JLS §11.2 / §4.12.4 / §16 still check exceptions, EF mutations, and DA/DU inside `cond`.
            self.da = VarSet::Top;
            self.du = VarSet::Top;
            let _ = self.check_bool_expr(cond);
            (None, target, VarSet::Top)
        }
    }

    fn run_for_pass(
        &mut self,
        label: Option<Symbol>,
        cond: Option<ExprId>,
        update: &[ExprId],
        body: StmtId,
    ) -> ((VarSet, VarSet), FlowTarget, VarSet) {
        let exit_normal = if let Some(c_expr) = cond {
            let c = self.check_bool_expr(c_expr);
            self.da = c.da_true;
            self.du = c.du_true;
            (c.da_false, c.du_false)
        } else {
            (VarSet::Top, VarSet::Top)
        };
        self.flow_targets
            .push(FlowTarget::new(label, true, false, false));
        let body_alive = self.check_stmt_id(body);
        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, true, false, false));
        let upd_reachable = body_alive || target.continue_da.is_some();
        let du_back = if upd_reachable {
            if !body_alive {
                self.da = VarSet::Top;
                self.du = VarSet::Top;
            }
            if let Some(cda) = &target.continue_da {
                self.da.intersect_with(cda);
            }
            if let Some(cdu) = &target.continue_du {
                self.du.intersect_with(cdu);
            }
            for &u in update {
                self.check_expr(u);
            }
            self.du.clone()
        } else {
            // Even when the update is unreachable (e.g. `for (...; cond; update) { break; }`),
            // JLS §11.2 / §4.12.4 / §16 still check exceptions, EF mutations, and DA/DU inside `update`.
            self.da = VarSet::Top;
            self.du = VarSet::Top;
            for &u in update {
                self.check_expr(u);
            }
            VarSet::Top
        };
        (exit_normal, target, du_back)
    }

    fn run_enhanced_for_pass(
        &mut self,
        label: Option<Symbol>,
        name: &crate::ast::Ident,
        is_final: bool,
        body: StmtId,
    ) -> (FlowTarget, VarSet) {
        self.declare_var(name.name, name.span, is_final, false, false, true);
        self.flow_targets
            .push(FlowTarget::new(label, true, false, false));
        let body_alive = self.check_stmt_id(body);
        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, true, false, false));
        let mut du_back = if body_alive {
            self.du.clone()
        } else {
            VarSet::Top
        };
        if let Some(cdu) = &target.continue_du {
            du_back.intersect_with(cdu);
        }
        (target, du_back)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles switch-statement fallthrough, pattern guards, DA/DU, and break targets"
    )]
    fn check_switch_stmt(&mut self, sw: &SwitchBlock, label: Option<Symbol>) -> bool {
        self.check_expr(sw.selector);
        let da_after_sel = self.da.clone();
        let du_after_sel = self.du.clone();
        let vars_before_switch = self.vars.len();

        self.flow_targets
            .push(FlowTarget::new(label, false, true, false));

        let mut has_default = self.sema.exhaustive_switches.contains(&sw.span);
        let mut is_arrow = false;
        let mut any_arrow_completes = false;
        let mut prev_fallthrough_alive = false;
        let mut prev_da = da_after_sel.clone();
        let mut prev_du = du_after_sel.clone();
        let mut exit_da = VarSet::Top;
        let mut exit_du = VarSet::Top;

        for (idx, arm) in sw.arms.iter().enumerate() {
            if arm.labels.iter().any(|l| {
                matches!(l, SwitchLabel::Default(_))
                    || matches!(
                        l,
                        SwitchLabel::Pattern(pat)
                            if self.sema.unconditional_patterns.contains(&pat.span())
                    )
            }) {
                has_default = true;
            }
            // Start arm state (JLS §16.2.9: switch-block locals from prior non-falling-through
            // arms are definitely unassigned and not definitely assigned at a new switch label).
            let mut arm_da_from_sel = da_after_sel.clone();
            let mut arm_du_from_sel = du_after_sel.clone();
            let var_count = self.vars.len();
            for id in vars_before_switch..var_count {
                arm_da_from_sel.remove(id, var_count);
                arm_du_from_sel.insert(id);
            }
            self.da = arm_da_from_sel;
            self.du = arm_du_from_sel;
            if matches!(arm.body, SwitchArmBody::Stmts(_)) && idx > 0 && prev_fallthrough_alive {
                self.check_pattern_fallthrough(sw.arms.get(idx - 1), arm);
                self.da.intersect_with(&prev_da);
                self.du.intersect_with(&prev_du);
            }
            for lbl in &arm.labels {
                self.declare_switch_label_patterns(lbl);
            }
            if let Some(g) = arm.guard {
                self.check_guard(g);
            }
            match &arm.body {
                SwitchArmBody::Block(b) => {
                    is_arrow = true;
                    if self.check_block(b, true) {
                        any_arrow_completes = true;
                        exit_da.intersect_with(&self.da);
                        exit_du.intersect_with(&self.du);
                    }
                }
                SwitchArmBody::Expr(e) => {
                    is_arrow = true;
                    self.check_expr(*e);
                    any_arrow_completes = true;
                    exit_da.intersect_with(&self.da);
                    exit_du.intersect_with(&self.du);
                }
                SwitchArmBody::Throw(e, sp) => {
                    is_arrow = true;
                    self.check_expr(*e);
                    self.check_throw_expr(*e, *sp);
                }
                SwitchArmBody::Stmts(stmts) => {
                    let mut alive = true;
                    let mut last_diverging_span: Option<Span> = None;
                    for &s in self.arena.stmt_list(*stmts) {
                        if alive {
                            alive = self.check_stmt_id(s);
                            if !alive {
                                last_diverging_span = Some(self.arena.stmt_span(s));
                            }
                        } else {
                            let stmt_span = self.arena.stmt_span(s);
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::REACHABILITY,
                                stmt_span,
                                "unreachable statement",
                            )
                            .with_help(
                                "remove or restructure the dead code after the preceding `return`, `throw`, `break`, or `continue`",
                            );
                            if let Some(div_span) = last_diverging_span
                                && !div_span.file.is_synthetic()
                                && div_span != stmt_span
                            {
                                diag = diag.with_label(Label::secondary(
                                    div_span,
                                    "any code following this statement is unreachable",
                                ));
                            }
                            self.diagnostics.push(diag);
                            break;
                        }
                    }
                    if alive
                        && !stmts.is_empty()
                        && self.is_lint_active("fallthrough")
                        && let Some(next_arm) = sw.arms.get(idx + 1)
                    {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                Some("fallthrough"),
                                next_arm.span,
                                "possible fall-through into case",
                            )
                            .with_help(
                                "add `break;`, `return`, or `throw` at the end of the preceding case, or use switch arrow syntax (`->`)",
                            ),
                        );
                    }
                    prev_fallthrough_alive = alive;
                    prev_da = self.da.clone();
                    prev_du = self.du.clone();
                    if idx + 1 == sw.arms.len() && alive {
                        exit_da.intersect_with(&self.da);
                        exit_du.intersect_with(&self.du);
                    }
                }
            }
        }

        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, false, true, false));
        let has_break = target.break_da.is_some();
        if !has_default {
            exit_da.intersect_with(&da_after_sel);
            exit_du.intersect_with(&du_after_sel);
        }
        if let Some(bda) = target.break_da {
            exit_da.intersect_with(&bda);
        }
        if let Some(bdu) = target.break_du {
            exit_du.intersect_with(&bdu);
        }

        let alive = if is_arrow {
            !has_default || any_arrow_completes || has_break
        } else {
            !has_default || prev_fallthrough_alive || has_break
        };
        if alive {
            self.da = exit_da;
            self.du = exit_du;
        } else {
            self.da = VarSet::Top;
            self.du = VarSet::Top;
        }
        alive
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Tracks JLS §16 DA/DU and fall-through across all switch expression arms"
    )]
    fn check_switch_expr(&mut self, sw: &SwitchBlock) -> BoolState {
        self.check_expr(sw.selector);
        let da_after_sel = self.da.clone();
        let du_after_sel = self.du.clone();
        let vars_before_switch = self.vars.len();

        self.flow_targets
            .push(FlowTarget::new(None, false, true, true));

        // JLS 16.1.6. Keep the two outcomes separate until the use of the switch
        // result determines whether normal completion or a specific outcome matters.
        let mut exit = BoolState::unreachable();
        let mut prev_fallthrough_alive = false;
        let mut prev_da = da_after_sel.clone();
        let mut prev_du = du_after_sel.clone();

        for (idx, arm) in sw.arms.iter().enumerate() {
            let mut arm_da_from_sel = da_after_sel.clone();
            let mut arm_du_from_sel = du_after_sel.clone();
            let var_count = self.vars.len();
            for id in vars_before_switch..var_count {
                arm_da_from_sel.remove(id, var_count);
                arm_du_from_sel.insert(id);
            }
            self.da = arm_da_from_sel;
            self.du = arm_du_from_sel;
            if matches!(arm.body, SwitchArmBody::Stmts(_)) && idx > 0 && prev_fallthrough_alive {
                self.check_pattern_fallthrough(sw.arms.get(idx - 1), arm);
                self.da.intersect_with(&prev_da);
                self.du.intersect_with(&prev_du);
            }
            for lbl in &arm.labels {
                self.declare_switch_label_patterns(lbl);
            }
            if let Some(g) = arm.guard {
                self.check_guard(g);
            }
            match &arm.body {
                SwitchArmBody::Expr(e) => {
                    exit.intersect_with(&self.check_bool_expr(*e));
                }
                SwitchArmBody::Throw(e, sp) => {
                    self.check_expr(*e);
                    self.check_throw_expr(*e, *sp);
                }
                SwitchArmBody::Block(b) => {
                    if self.check_block(b, true) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::FLOW,
                                b.span,
                                "switch rule completes without providing a value",
                            )
                            .with_help(
                                "produce a value with `yield <expr>;` or throw an exception on every path in this switch arm",
                            ),
                        );
                    }
                }
                SwitchArmBody::Stmts(stmts) => {
                    let mut alive = true;
                    let mut last_diverging_span: Option<Span> = None;
                    for &s in self.arena.stmt_list(*stmts) {
                        if alive {
                            alive = self.check_stmt_id(s);
                            if !alive {
                                last_diverging_span = Some(self.arena.stmt_span(s));
                            }
                        } else {
                            let stmt_span = self.arena.stmt_span(s);
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::REACHABILITY,
                                stmt_span,
                                "unreachable statement",
                            )
                            .with_help(
                                "remove or restructure the dead code after the preceding `return`, `throw`, `break`, or `continue`",
                            );
                            if let Some(div_span) = last_diverging_span
                                && !div_span.file.is_synthetic()
                                && div_span != stmt_span
                            {
                                diag = diag.with_label(Label::secondary(
                                    div_span,
                                    "any code following this statement is unreachable",
                                ));
                            }
                            self.diagnostics.push(diag);
                            break;
                        }
                    }
                    if alive
                        && !stmts.is_empty()
                        && self.is_lint_active("fallthrough")
                        && let Some(next_arm) = sw.arms.get(idx + 1)
                    {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                Some("fallthrough"),
                                next_arm.span,
                                "possible fall-through into case",
                            )
                            .with_help(
                                "add `yield <expr>;` or `throw` at the end of the preceding case, or use switch arrow syntax (`->`)",
                            ),
                        );
                    }
                    if alive && idx + 1 == sw.arms.len() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::FLOW,
                                arm.span,
                                "switch expression completes without providing a value",
                            )
                            .with_help(
                                "end this switch arm with `yield <expr>;` or throw an exception on every path",
                            ),
                        );
                    }
                    prev_fallthrough_alive = alive;
                    prev_da = self.da.clone();
                    prev_du = self.du.clone();
                }
            }
        }

        let target = self
            .flow_targets
            .pop()
            .unwrap_or_else(|| FlowTarget::new(None, false, true, true));
        if let Some(yields) = target.yields {
            exit.intersect_with(&yields);
        }
        exit
    }

    fn check_guard(&mut self, guard: ExprId) {
        let saved_guard_limit = self.guard_var_limit.replace(self.vars.len());
        let state = self.check_bool_expr(guard);
        self.guard_var_limit = saved_guard_limit;
        self.da = state.da_true;
        self.du = state.du_true;
    }

    fn check_pattern_fallthrough(&mut self, previous: Option<&SwitchArm>, arm: &SwitchArm) {
        if let Some(span) = binding_pattern_span(arm) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::FLOW,
                    span,
                    "illegal fall-through to a pattern",
                )
                .with_help("end the preceding group before this pattern introduces a variable"),
            );
        } else if let Some(prev) = previous
            && matches!(prev.body, SwitchArmBody::Stmts(stmts) if stmts.is_empty())
            && let Some(span) = binding_pattern_span(prev)
        {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::FLOW,
                    span,
                    "illegal fall-through from a pattern",
                )
                .with_help("give the binding pattern its own statement group"),
            );
        }
    }

    fn declare_switch_label_patterns(&mut self, lbl: &SwitchLabel) {
        match lbl {
            SwitchLabel::Pattern(p) => self.declare_pattern_vars(p),
            SwitchLabel::Expr(e) => self.check_expr(*e),
            SwitchLabel::Default(_) | SwitchLabel::Null(_) => {}
        }
    }

    fn declare_pattern_vars(&mut self, pat: &Pattern) {
        match pat {
            Pattern::Unnamed(_) => {}
            Pattern::Type {
                modifiers, name, ..
            } => {
                if let Some(id) = name {
                    self.declare_var(
                        id.name,
                        id.span,
                        modifiers.flags.contains(ModifierFlags::FINAL),
                        false,
                        false,
                        true,
                    );
                }
            }
            Pattern::Record { components, .. } => {
                for c in components {
                    self.declare_pattern_vars(c);
                }
            }
        }
    }

    fn check_throw_expr(&mut self, value: ExprId, span: Span) {
        let stripped = strip_parens(self.arena, value);
        if let Some(Resolution::Local { decl_span, .. }) = self.sema.get_resolution(stripped)
            && let Some(precise) = self.catch_precise_throws.get(decl_span).cloned()
        {
            // JLS §11.2.2 precise rethrow of a final or effectively-final catch parameter!
            for ex in &precise {
                self.record_thrown_exception(ex, span);
            }
            return;
        }
        let ty = self.sema.get_type(value).clone();
        self.record_thrown_exception(&ty, span);
    }

    fn check_resource_close_throws(&mut self, res_ty: &Type, span: Span) {
        let throws = collect_close_throws(self.symbols, res_ty);
        for ex in &throws {
            self.record_thrown_exception_with_origin(
                ex,
                span,
                Some(
                    "thrown by implicit `AutoCloseable.close()` at end of `try`-with-resources"
                        .to_string(),
                ),
            );
        }
    }

    fn check_try_resource_expr_finality(&mut self, expr_id: ExprId) {
        let stripped = strip_parens(self.arena, expr_id);
        let span = self.arena.expr_span(expr_id);
        match self.sema.get_resolution(stripped) {
            Some(Resolution::Local { decl_span, .. }) => {
                if let Some(&id) = self.locals_by_span.get(decl_span)
                    && let Some(var) = self.vars.get_mut(id)
                {
                    var.captures.push((span, CaptureKind::TryResource));
                }
            }
            Some(Resolution::Field { owner, name, .. }) => {
                let declaring = self.sema.field_declaration_owner(stripped, *owner);
                if let Some(cls) = self.symbols.get_class_sym(declaring)
                    && let Some(field) = cls.find_field(*name)
                    && !field.is_final()
                {
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::FLOW,
                        span,
                        format!(
                            "variable {name} used as a try-with-resources resource neither final nor effectively final"
                        ),
                    )
                    .with_help(format!(
                        "declare a local resource variable inside the `try (...)` header (e.g., `try (var r = {name})`), or mark field `{name}` `final`"
                    ));
                    if !field.span.file.is_synthetic() && field.span != span {
                        diag = diag.with_label(Label::secondary(
                            field.span,
                            "field declared here without `final`",
                        ));
                    }
                    self.diagnostics.push(diag);
                }
            }
            _ => {}
        }
    }

    fn const_bool(&self, expr_id: ExprId) -> Option<bool> {
        match self.sema.get_const(expr_id) {
            Some(ConstValue::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    /// JLS §16.1 boolean expression analysis returning separate `(DA, DU)` states for true and
    /// false outcomes (supporting `&&`, `||`, `!`, `?:`, and compile-time boolean constants).
    fn check_bool_expr(&mut self, expr_id: ExprId) -> BoolState {
        crate::grow_stack(|| self.check_bool_expr_inner(expr_id))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles all JLS §16.1 boolean flow cases including logical operators, conditionals, switches, and constants"
    )]
    fn check_bool_expr_inner(&mut self, expr_id: ExprId) -> BoolState {
        let mut res = match &self.arena.expr(expr_id).kind {
            ExprKind::Paren(inner) => self.check_bool_expr(*inner),
            ExprKind::Switch(sw) => self.check_switch_expr(sw),
            ExprKind::Unary {
                op: UnaryOp::LogNot,
                expr: inner,
            } => {
                let s = self.check_bool_expr(*inner);
                BoolState {
                    da_true: s.da_false,
                    du_true: s.du_false,
                    da_false: s.da_true,
                    du_false: s.du_true,
                    true_possible: s.false_possible,
                    false_possible: s.true_possible,
                }
            }
            ExprKind::Binary {
                op: BinaryOp::LogAnd,
                left,
                right,
            } => {
                let l = self.check_bool_expr(*left);
                self.da = l.da_true;
                self.du = l.du_true;
                let r = self.check_bool_expr(*right);
                let mut da_false = l.da_false;
                da_false.intersect_with(&r.da_false);
                let mut du_false = l.du_false;
                du_false.intersect_with(&r.du_false);
                BoolState {
                    da_true: r.da_true,
                    du_true: r.du_true,
                    da_false,
                    du_false,
                    true_possible: l.true_possible && r.true_possible,
                    false_possible: l.false_possible || (l.true_possible && r.false_possible),
                }
            }
            ExprKind::Binary {
                op: BinaryOp::LogOr,
                left,
                right,
            } => {
                let l = self.check_bool_expr(*left);
                self.da = l.da_false;
                self.du = l.du_false;
                let r = self.check_bool_expr(*right);
                let mut da_true = l.da_true;
                da_true.intersect_with(&r.da_true);
                let mut du_true = l.du_true;
                du_true.intersect_with(&r.du_true);
                BoolState {
                    da_true,
                    du_true,
                    da_false: r.da_false,
                    du_false: r.du_false,
                    true_possible: l.true_possible || (l.false_possible && r.true_possible),
                    false_possible: l.false_possible && r.false_possible,
                }
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                let c = self.check_bool_expr(*cond);
                self.da = c.da_true;
                self.du = c.du_true;
                let t = self.check_bool_expr(*then_expr);
                self.da = c.da_false;
                self.du = c.du_false;
                let e = self.check_bool_expr(*else_expr);
                let mut da_true = t.da_true;
                da_true.intersect_with(&e.da_true);
                let mut du_true = t.du_true;
                du_true.intersect_with(&e.du_true);
                let mut da_false = t.da_false;
                da_false.intersect_with(&e.da_false);
                let mut du_false = t.du_false;
                du_false.intersect_with(&e.du_false);
                let (cond_t, cond_f) = (c.true_possible, c.false_possible);
                let true_possible = (cond_t && t.true_possible) || (cond_f && e.true_possible);
                let false_possible = (cond_t && t.false_possible) || (cond_f && e.false_possible);
                BoolState {
                    da_true,
                    du_true,
                    da_false,
                    du_false,
                    true_possible,
                    false_possible,
                }
            }
            _ => {
                self.check_expr(expr_id);
                BoolState::from_pair(self.da.clone(), self.du.clone())
            }
        };
        match self.const_bool(expr_id) {
            Some(true) => {
                res.da_false = VarSet::Top;
                res.du_false = VarSet::Top;
                res.false_possible = false;
            }
            Some(false) => {
                res.da_true = VarSet::Top;
                res.du_true = VarSet::Top;
                res.true_possible = false;
            }
            None => {}
        }
        res
    }

    fn check_local_declaration(&mut self, decl: &crate::ast::LocalVarDecl) {
        let is_final = decl.modifiers.flags.contains(ModifierFlags::FINAL);
        for var in &decl.declarators {
            let id = self.declare_var(
                var.name.name,
                var.name.span,
                is_final,
                is_final && var.init.is_none(),
                false,
                false,
            );
            if let Some(init) = var.init {
                self.check_expr(init);
                self.da.insert(id);
                self.du.remove(id, self.vars.len());
            }
        }
    }

    fn check_local_read(&mut self, decl_span: Span, use_span: Span) {
        let Some(&id) = self.locals_by_span.get(&decl_span) else {
            return;
        };
        if !self.saw_error_stmt
            && !self.da.contains(id)
            && self.reported_uninit.insert((id, use_span))
            && let Some(var) = self.vars.get(id)
        {
            let name = var.name;
            let decl = var.decl_span;
            let mut diag = Diagnostic::error(
                DiagnosticCode::FLOW,
                use_span,
                format!("variable {name} might not have been initialized"),
            )
            .with_help(format!(
                "initialize `{name}` before reading it (for example, give it a default value at its declaration or assign it on every branch)"
            ));
            if !decl.file.is_synthetic() && decl != use_span {
                diag = diag.with_label(Label::secondary(
                    decl,
                    "declared here without an initializer",
                ));
            }
            self.diagnostics.push(diag);
        }
        if let Some(var) = self.vars.get_mut(id)
            && !var.is_field
        {
            if self.scope_depth > var.scope_depth {
                var.captures.push((use_span, self.inner_capture_kind));
            } else if self.guard_var_limit.is_some_and(|limit| id < limit) {
                var.captures.push((use_span, CaptureKind::Guard));
            }
        }
    }

    fn check_blank_final_field_read(&mut self, owner: Symbol, decl_span: Span, use_span: Span) {
        if owner.as_str() != self.current_class {
            return;
        }
        let Some(&id) = self.fields_by_span.get(&decl_span) else {
            return;
        };
        if let Some(var) = self.vars.get(id)
            && var.is_field
            && var.is_blank_final
            && !self.saw_error_stmt
            && !self.da.contains(id)
            && self.reported_uninit.insert((id, use_span))
        {
            let name = var.name;
            let decl = var.decl_span;
            let mut diag = Diagnostic::error(
                DiagnosticCode::FLOW,
                use_span,
                format!("variable {name} might not have been initialized"),
            )
            .with_help(format!(
                "assign `final` field `{name}` before reading it, or initialize it at its declaration"
            ));
            if !decl.file.is_synthetic() && decl != use_span {
                diag = diag.with_label(Label::secondary(
                    decl,
                    "declared `final` here without an initializer",
                ));
            }
            self.diagnostics.push(diag);
        }
    }

    /// Return the tracked variable ID if `target` is a simple local variable or a directly
    /// assignable blank final field of the current class (`f`, `this.f`, or `C.F`).
    fn resolve_tracked_write_target(&self, target: ExprId) -> Option<usize> {
        let stripped = strip_parens(self.arena, target);
        match (
            &self.arena.expr(stripped).kind,
            self.sema.get_resolution(stripped),
        ) {
            (ExprKind::Ident(_), Some(Resolution::Local { decl_span, .. })) => {
                self.locals_by_span.get(decl_span).copied()
            }
            (
                ExprKind::Ident(_),
                Some(Resolution::Field {
                    owner, decl_span, ..
                }),
            ) if owner.as_str() == self.current_class => {
                self.fields_by_span.get(decl_span).copied().filter(|&id| {
                    self.vars
                        .get(id)
                        .is_some_and(|v| v.scope_depth == self.scope_depth)
                })
            }
            (
                ExprKind::FieldAccess { receiver, .. },
                Some(Resolution::Field {
                    owner,
                    is_static,
                    decl_span,
                    ..
                }),
            ) if owner.as_str() == self.current_class => {
                let valid_qual =
                    !*is_static && matches!(self.arena.expr(*receiver).kind, ExprKind::This(None));
                if valid_qual {
                    self.fields_by_span.get(decl_span).copied().filter(|&id| {
                        self.vars
                            .get(id)
                            .is_some_and(|v| v.scope_depth == self.scope_depth)
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn handle_tracked_plain_assign(&mut self, id: usize, target_span: Span) {
        let mut reported_dup = false;
        if let Some(var) = self.vars.get_mut(id) {
            if var.is_blank_final && !self.du.contains(id) {
                reported_dup = true;
                let name = var.name;
                let decl = var.decl_span;
                let first_assign = var.first_assign_span;
                let mut diag = Diagnostic::error(
                    DiagnosticCode::FLOW,
                    target_span,
                    format!("variable {name} might already have been assigned"),
                )
                .with_help(format!(
                    "remove `final` from `{name}` if it needs multiple assignments, or ensure it is assigned at most once"
                ));
                if !decl.file.is_synthetic() && decl != target_span {
                    diag = diag.with_label(Label::secondary(decl, "declared `final` here"));
                }
                if let Some(first_span) = first_assign
                    && !first_span.file.is_synthetic()
                    && first_span != target_span
                {
                    diag = diag.with_label(Label::secondary(first_span, "first assigned here"));
                }
                self.diagnostics.push(diag);
            }
            let _ = var.first_assign_span.get_or_insert(target_span);
            if !var.is_field {
                let in_nested_scope = self.scope_depth > var.scope_depth;
                let in_guard_capture =
                    !in_nested_scope && self.guard_var_limit.is_some_and(|limit| id < limit);
                // An earlier switch label's initializer may have been bypassed.
                // A blank final is checked for duplicate assignments above, even
                // when constant folding makes a branch both DA and DU.
                if !self.du.contains(id)
                    || (self.da.contains(id) && !var.is_blank_final)
                    || in_nested_scope
                    || in_guard_capture
                {
                    var.mutated_non_ef = true;
                    let _ = var.mutated_span.get_or_insert(target_span);
                }
                if in_nested_scope {
                    var.captures.push((target_span, self.inner_capture_kind));
                } else if in_guard_capture {
                    var.captures.push((target_span, CaptureKind::Guard));
                }
            }
        }
        if reported_dup {
            self.reported_already_assigned.insert(id);
        }
        self.da.insert(id);
        self.du.remove(id, self.vars.len());
        self.record_var_write(id);
    }

    fn handle_tracked_compound_or_inc(&mut self, id: usize, target_span: Span) {
        // Compound assignment and `++`/`--` READ the variable before writing it!
        if let Some(var) = self.vars.get_mut(id) {
            if !self.saw_error_stmt
                && !self.da.contains(id)
                && self.reported_uninit.insert((id, target_span))
            {
                let name = var.name;
                let decl = var.decl_span;
                let mut diag = Diagnostic::error(
                    DiagnosticCode::FLOW,
                    target_span,
                    format!("variable {name} might not have been initialized"),
                )
                .with_help(format!(
                    "initialize `{name}` before updating it (compound assignment and `++`/`--` read the current value first)"
                ));
                if !decl.file.is_synthetic() && decl != target_span {
                    diag = diag.with_label(Label::secondary(
                        decl,
                        "declared here without an initializer",
                    ));
                }
                self.diagnostics.push(diag);
            }
            if !var.is_field {
                var.mutated_non_ef = true;
                let _ = var.mutated_span.get_or_insert(target_span);
                if self.scope_depth > var.scope_depth {
                    var.captures.push((target_span, self.inner_capture_kind));
                } else if self.guard_var_limit.is_some_and(|limit| id < limit) {
                    var.captures.push((target_span, CaptureKind::Guard));
                }
            }
        }
        self.da.insert(id);
        self.du.remove(id, self.vars.len());
        self.record_var_write(id);
    }

    fn check_expr(&mut self, expr_id: ExprId) {
        crate::grow_stack(|| self.check_expr_inner(expr_id));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Explicitly handles every AST ExprKind for DA/DU, captures, and checked exceptions"
    )]
    fn check_expr_inner(&mut self, expr_id: ExprId) {
        let expr = self.arena.expr(expr_id);
        let expr_span = expr.span;
        if self.sema.get_type(expr_id).contains_error() {
            self.saw_error_stmt = true;
        }
        match &expr.kind {
            ExprKind::Error => {
                self.saw_error_stmt = true;
            }
            ExprKind::Literal(_)
            | ExprKind::This(_)
            | ExprKind::Super(_)
            | ExprKind::ClassLiteral(_) => {}
            ExprKind::Ident(_) => match self.sema.get_resolution(expr_id) {
                Some(Resolution::Local { decl_span, .. }) => {
                    self.check_local_read(*decl_span, expr_span);
                }
                Some(Resolution::Field {
                    owner, decl_span, ..
                }) => {
                    self.check_blank_final_field_read(*owner, *decl_span, expr_span);
                }
                _ => {}
            },
            ExprKind::FieldAccess { receiver, name } => {
                self.check_expr(*receiver);
                if matches!(
                    self.arena.expr(strip_parens(self.arena, *receiver)).kind,
                    ExprKind::This(None)
                ) && let Some(Resolution::Field {
                    owner,
                    decl_span,
                    is_static: false,
                    ..
                }) = self.sema.get_resolution(expr_id)
                {
                    self.check_blank_final_field_read(*owner, *decl_span, name.span);
                }
            }
            ExprKind::Paren(inner) | ExprKind::Cast { expr: inner, .. } => self.check_expr(*inner),
            ExprKind::InstanceOf(io) => {
                self.check_expr(io.expr);
                if let crate::ast::InstanceOfCheck::Pattern(pat) = &io.check {
                    self.declare_pattern_vars(pat);
                }
            }
            ExprKind::ArrayAccess { array, index } => {
                self.check_expr(*array);
                self.check_expr(*index);
            }
            ExprKind::NewArray(na) => {
                for d in na.dims.iter().flatten() {
                    self.check_expr(*d);
                }
                if let Some(init) = &na.initializer {
                    self.check_array_init(init);
                }
            }
            ExprKind::ArrayInit(init) => self.check_array_init(init),
            ExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                    if let Some(id) = self.resolve_tracked_write_target(*inner) {
                        self.handle_tracked_compound_or_inc(id, self.arena.expr_span(*inner));
                    } else {
                        self.check_expr(*inner);
                    }
                }
                UnaryOp::LogNot => {
                    let s = self.check_bool_expr(*inner);
                    let (da, du) = s.merge_normal();
                    self.da = da;
                    self.du = du;
                }
                UnaryOp::Plus | UnaryOp::Neg | UnaryOp::BitNot => self.check_expr(*inner),
            },
            ExprKind::Binary { op, left, right } => match op {
                BinaryOp::LogAnd | BinaryOp::LogOr => {
                    let s = self.check_bool_expr(expr_id);
                    let (da, du) = s.merge_normal();
                    self.da = da;
                    self.du = du;
                }
                _ => {
                    self.check_expr(*left);
                    self.check_expr(*right);
                }
            },
            ExprKind::Assign { op, target, value } => {
                let stripped = strip_parens(self.arena, *target);
                let target_span = self.arena.expr_span(stripped);
                if *op == AssignOp::Assign {
                    if let Some(id) = self.resolve_tracked_write_target(*target) {
                        // Simple variable / blank-final field plain assignment: evaluate RHS first!
                        self.check_expr(*value);
                        self.handle_tracked_plain_assign(id, target_span);
                    } else {
                        // Complex LHS (e.g. `arr[i] = v`, `obj.f = v`): evaluate LHS subexpressions
                        // left-to-right BEFORE RHS (JLS §15.26.1)!
                        self.check_expr(*target);
                        self.check_expr(*value);
                    }
                } else if let Some(id) = self.resolve_tracked_write_target(*target) {
                    // Compound assignment (`x += v`): read LHS BEFORE evaluating RHS!
                    self.handle_tracked_compound_or_inc(id, target_span);
                    self.check_expr(*value);
                } else {
                    self.check_expr(*target);
                    self.check_expr(*value);
                }
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                let c = self.check_bool_expr(*cond);
                self.da = c.da_true;
                self.du = c.du_true;
                self.check_expr(*then_expr);
                let then_da = self.da.clone();
                let then_du = self.du.clone();

                self.da = c.da_false;
                self.du = c.du_false;
                self.check_expr(*else_expr);
                self.da.intersect_with(&then_da);
                self.du.intersect_with(&then_du);
            }
            ExprKind::MethodCall(id) => {
                let mc = self.arena.method_call(*id);
                if let Some(r) = mc.receiver {
                    self.check_expr(r);
                }
                for &a in self.arena.expr_list(mc.args) {
                    self.check_expr(a);
                }
                if let Some(throws) = self.sema.call_throws.get(&expr_id) {
                    for ex in throws {
                        self.record_thrown_exception_with_origin(
                            ex,
                            expr_span,
                            Some(format!("thrown by call to `{}(...)`", mc.name.name)),
                        );
                    }
                }
            }
            ExprKind::NewClass(nc) => {
                if let Some(q) = nc.qualifier {
                    self.check_expr(q);
                }
                for &a in self.arena.expr_list(nc.args) {
                    self.check_expr(a);
                }
                if let Some(throws) = self.sema.call_throws.get(&expr_id) {
                    for ex in throws {
                        self.record_thrown_exception_with_origin(
                            ex,
                            expr_span,
                            Some("thrown by constructor invocation".to_string()),
                        );
                    }
                }
                if let Some(body) = &nc.anonymous_body {
                    let anon_name = self
                        .sema
                        .anonymous_classes
                        .get(&expr_id)
                        .cloned()
                        .unwrap_or_default();
                    self.check_nested_inner_class_members(&anon_name, body, true);
                }
            }
            ExprKind::Switch(sw) => {
                (self.da, self.du) = self.check_switch_expr(sw).merge_normal();
            }
            ExprKind::Lambda(lam) => {
                let saved_da = self.da.clone();
                let saved_du = self.du.clone();
                let saved_targets = std::mem::take(&mut self.flow_targets);
                let saved_ctor_finals = std::mem::take(&mut self.ctor_blank_finals);
                let saved_pending_inst = self.pending_inst_init.take();
                let saved_guard_limit = self.guard_var_limit.take();
                let saved_kind = self.inner_capture_kind;
                let saved_stmt_span = self.current_stmt_span.take();
                let saved_throws_insert = self.throws_insert.take();
                let saved_enclosing_method = self.enclosing_method_span.take();

                let saved_saw_error = self.saw_error_stmt;
                self.saw_error_stmt = false;
                let (allowed_throws, is_void_return, expected_ret) =
                    if let Some(ft) = self.sema.lambda_targets.get(&expr_id) {
                        (
                            ft.sam_throws.clone(),
                            ft.sam_return_type == Type::Void || ft.sam_return_type.is_error(),
                            Some(ft.sam_return_type.clone()),
                        )
                    } else {
                        // Broken lambda target: suppress cascading uncaught-exception diagnostics.
                        (vec![Type::Error], true, None)
                    };

                self.scope_depth += 1;
                self.inner_capture_kind = CaptureKind::Lambda;
                self.exc_scopes.push(ExceptionScope::Boundary {
                    allowed: allowed_throws,
                    propagate_to_parent: false,
                    is_lambda: true,
                    enclosing_span: None,
                });

                match &lam.params {
                    LambdaParams::SingleInferred(id) => {
                        self.declare_var(id.name, id.span, false, false, false, true);
                    }
                    LambdaParams::Inferred(ids) => {
                        for id in ids {
                            self.declare_var(id.name, id.span, false, false, false, true);
                        }
                    }
                    LambdaParams::Typed(ps) => {
                        for p in ps {
                            self.declare_var(
                                p.name.name,
                                p.name.span,
                                p.modifiers.flags.contains(ModifierFlags::FINAL),
                                false,
                                false,
                                true,
                            );
                        }
                    }
                }

                match &lam.body {
                    LambdaBody::Expr(e) => self.check_expr(*e),
                    LambdaBody::Block(b) => {
                        let completes_normally = self.check_block(b, true);
                        if !is_void_return && completes_normally && !self.saw_error_stmt {
                            let end = b.span.range.end;
                            let closing_span = Span::new(
                                b.span.file,
                                crate::span::TextRange::new(end.saturating_sub(1), end),
                            );
                            let help = expected_ret.map_or_else(
                                || "ensure every control-flow path returns a value or throws an exception".to_string(),
                                |rt| format!("ensure every control-flow path returns a value of type `{rt}` or throws an exception"),
                            );
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::MISSING_RETURN,
                                    closing_span,
                                    "missing return statement",
                                )
                                .with_help(help),
                            );
                        }
                    }
                }

                let _ = self.exc_scopes.pop();
                self.scope_depth -= 1;
                self.inner_capture_kind = saved_kind;
                self.current_stmt_span = saved_stmt_span;
                self.throws_insert = saved_throws_insert;
                self.enclosing_method_span = saved_enclosing_method;
                self.guard_var_limit = saved_guard_limit;
                self.pending_inst_init = saved_pending_inst;
                self.ctor_blank_finals = saved_ctor_finals;
                self.flow_targets = saved_targets;
                self.da = saved_da;
                self.du = saved_du;
                self.saw_error_stmt = saved_saw_error;
            }
            ExprKind::MethodRef(mr) => {
                if let MethodRefReceiver::Expr(e) = &mr.receiver {
                    self.check_expr(*e);
                }
            }
        }
    }

    fn check_array_init(&mut self, init: &ArrayInit) {
        for &e in self.arena.expr_list(init.elements) {
            self.check_expr(e);
        }
    }

    fn check_local_type_flow(&mut self, decl: &TypeDecl, enclosing: Option<&str>) {
        let (anns, members) = match decl {
            TypeDecl::Class(d) => (d.modifiers.annotations.as_slice(), d.members.as_slice()),
            TypeDecl::Interface(d) => (d.modifiers.annotations.as_slice(), d.members.as_slice()),
            TypeDecl::Annotation(d) => (d.modifiers.annotations.as_slice(), d.members.as_slice()),
            // Records and enums are implicitly static and have no enclosing locals to capture.
            TypeDecl::Record(_) | TypeDecl::Enum(_) => {
                check_type_flow(
                    decl,
                    "",
                    enclosing,
                    &self.suppressed_warnings,
                    self.arena,
                    self.sema,
                    self.symbols,
                    self.lint,
                    self.diagnostics,
                );
                return;
            }
            TypeDecl::Error(_) => return,
        };
        if let Some(local_name) = type_internal_name(decl, "", enclosing, self.symbols) {
            let pushed = self.push_suppress_annotations(anns);
            self.check_nested_inner_class_members(&local_name, members, false);
            if pushed {
                let _ = self.suppressed_warnings.pop();
            }
        }
    }

    /// Analyze a local or anonymous class declared inside a method/block while keeping enclosing
    /// local variables visible for effectively-final capture and DA checks!
    #[expect(
        clippy::too_many_lines,
        reason = "Analyzes local/anonymous class fields, initializers, methods, constructors, and nested types"
    )]
    fn check_nested_inner_class_members(
        &mut self,
        nested_name: &str,
        members: &[MemberDecl],
        is_anonymous: bool,
    ) {
        let saved_class = std::mem::replace(&mut self.current_class, nested_name.to_string());
        let saved_da = self.da.clone();
        let saved_du = self.du.clone();
        let saved_targets = std::mem::take(&mut self.flow_targets);
        let saved_ctor_finals = std::mem::take(&mut self.ctor_blank_finals);
        let saved_pending_inst = self.pending_inst_init.take();
        let saved_guard_limit = self.guard_var_limit.take();
        let saved_reachable_writes = self.reachable_writes.take();
        let saved_reported_already =
            std::mem::replace(&mut self.reported_already_assigned, VarSet::empty());
        let saved_kind = self.inner_capture_kind;
        let saved_stmt_span = self.current_stmt_span.take();
        let saved_throws_insert = self.throws_insert.take();
        let saved_enclosing_method = self.enclosing_method_span.take();

        self.scope_depth += 1;
        self.inner_capture_kind = CaptureKind::InnerClass;

        // Collect blank final static & instance fields and constructor throws for local/anonymous classes.
        let mut ctor_throws: Vec<Vec<Type>> = Vec::new();
        let mut blank_static_finals: Vec<(usize, Symbol, Span)> = Vec::new();
        let mut blank_instance_finals: Vec<(usize, Symbol, Span)> = Vec::new();
        let mut has_explicit_ctor = false;
        let nested_sym = Symbol::intern(nested_name);
        let is_iface_or_annot = self
            .symbols
            .get_class_sym(nested_sym)
            .is_some_and(|c| c.is_interface());
        for m in members {
            match m {
                MemberDecl::Field(f)
                    if !is_iface_or_annot && f.modifiers.flags.contains(ModifierFlags::FINAL) =>
                {
                    let is_static = f.modifiers.flags.contains(ModifierFlags::STATIC);
                    for decl in &f.declarators {
                        if decl.init.is_none() {
                            let id = self.declare_var(
                                decl.name.name,
                                decl.name.span,
                                true,
                                true,
                                true,
                                false,
                            );
                            if is_static {
                                blank_static_finals.push((id, decl.name.name, decl.name.span));
                            } else {
                                blank_instance_finals.push((id, decl.name.name, decl.name.span));
                            }
                        }
                    }
                }
                MemberDecl::Constructor(c) if !is_anonymous => {
                    has_explicit_ctor = true;
                    ctor_throws.push(
                        self.sema
                            .member_throws
                            .get(&c.span)
                            .cloned()
                            .unwrap_or_default(),
                    );
                }
                _ => {}
            }
        }
        let local_inst_allowed = intersect_all_throws(self.symbols, &ctor_throws);

        // Run instance field initializers & instance `{ ... }` blocks in source order first so
        // blank-final instance fields initialized there are visible to constructors & end-of-init checks.
        let mut inst_da = saved_da.clone();
        let mut inst_du = saved_du.clone();
        let (prologue_da, prologue_du) = self.prologue_state(
            members,
            blank_instance_finals
                .iter()
                .map(|&(id, name, span)| (id, (name, span))),
        );
        let var_count = self.vars.len();
        for &(id, _, _) in &blank_instance_finals {
            if prologue_da.contains(id) {
                inst_da.insert(id);
            } else {
                inst_da.remove(id, var_count);
            }
            if prologue_du.contains(id) {
                inst_du.insert(id);
            } else {
                inst_du.remove(id, var_count);
            }
        }
        self.reachable_writes = Some(VarSet::empty());
        let mut inst_alive = true;
        for member in members {
            match member {
                MemberDecl::Field(f) if !f.modifiers.flags.contains(ModifierFlags::STATIC) => {
                    self.da = inst_da.clone();
                    self.du = inst_du.clone();
                    for &(id, _, _) in &blank_static_finals {
                        self.da.insert(id);
                    }
                    let propagate = is_anonymous;
                    let allowed = if is_anonymous {
                        Vec::new()
                    } else {
                        local_inst_allowed.clone()
                    };
                    self.exc_scopes.push(ExceptionScope::Boundary {
                        allowed,
                        propagate_to_parent: propagate,
                        is_lambda: false,
                        enclosing_span: None,
                    });
                    let pushed = self.push_suppress_annotations(&f.modifiers.annotations);
                    for decl in &f.declarators {
                        if let Some(init) = decl.init {
                            self.check_expr(init);
                        }
                    }
                    if pushed {
                        let _ = self.suppressed_warnings.pop();
                    }
                    let _ = self.exc_scopes.pop();
                    inst_da = self.da.clone();
                    inst_du = self.du.clone();
                }
                MemberDecl::Initializer {
                    is_static: false,
                    block,
                    ..
                } => {
                    self.da = inst_da.clone();
                    self.du = inst_du.clone();
                    for &(id, _, _) in &blank_static_finals {
                        self.da.insert(id);
                    }
                    let propagate = is_anonymous;
                    let allowed = if is_anonymous {
                        Vec::new()
                    } else {
                        local_inst_allowed.clone()
                    };
                    self.exc_scopes.push(ExceptionScope::Boundary {
                        allowed,
                        propagate_to_parent: propagate,
                        is_lambda: false,
                        enclosing_span: None,
                    });
                    if !self.check_block(block, true) {
                        inst_alive = false;
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::REACHABILITY,
                                block.span,
                                "initializer must be able to complete normally",
                            )
                            .with_help(
                                "remove the unconditional `throw` so the instance initializer can finish",
                            ),
                        );
                    }
                    let _ = self.exc_scopes.pop();
                    inst_da = self.da.clone();
                    inst_du = self.du.clone();
                }
                _ => {}
            }
        }
        let inst_written = self.reachable_writes.take().unwrap_or_else(VarSet::empty);
        let inst_reported = std::mem::replace(&mut self.reported_already_assigned, VarSet::empty());
        let mut pure_inst_da = VarSet::empty();
        let mut pure_inst_du = VarSet::empty();
        for &(id, _, _) in &blank_instance_finals {
            if inst_written.contains(id) {
                if inst_da.contains(id) {
                    pure_inst_da.insert(id);
                }
                if inst_du.contains(id) {
                    pure_inst_du.insert(id);
                }
            } else {
                pure_inst_du.insert(id);
            }
        }
        if !has_explicit_ctor
            && !is_anonymous
            && let Some(cls) = self.symbols.get_class_sym(nested_sym)
        {
            check_default_constructor_throws(
                nested_sym,
                cls.name_span,
                self.sema,
                self.symbols,
                self.diagnostics,
            );
        }
        if !has_explicit_ctor && inst_alive {
            for (id, name, span) in &blank_instance_finals {
                if !pure_inst_da.contains(*id) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            *span,
                            format!("variable {name} might not have been initialized"),
                        )
                        .with_help(format!(
                            "initialize `final` field `{name}` at its declaration, in an instance initializer, or in every constructor"
                        )),
                    );
                }
            }
        }

        // Run static field initializers & `static { ... }` blocks in source order (Java 16+).
        let mut static_da = saved_da.clone();
        let mut static_du = saved_du.clone();
        for &(id, _, _) in &blank_static_finals {
            static_du.insert(id);
        }
        let mut static_alive = true;
        for member in members {
            match member {
                MemberDecl::Field(f) if f.modifiers.flags.contains(ModifierFlags::STATIC) => {
                    self.da = static_da.clone();
                    self.du = static_du.clone();
                    self.exc_scopes.push(ExceptionScope::Boundary {
                        allowed: Vec::new(),
                        propagate_to_parent: false,
                        is_lambda: false,
                        enclosing_span: None,
                    });
                    let pushed = self.push_suppress_annotations(&f.modifiers.annotations);
                    for decl in &f.declarators {
                        if let Some(init) = decl.init {
                            self.check_expr(init);
                        }
                    }
                    if pushed {
                        let _ = self.suppressed_warnings.pop();
                    }
                    let _ = self.exc_scopes.pop();
                    static_da = self.da.clone();
                    static_du = self.du.clone();
                }
                MemberDecl::Initializer {
                    is_static: true,
                    block,
                    ..
                } => {
                    self.da = static_da.clone();
                    self.du = static_du.clone();
                    self.exc_scopes.push(ExceptionScope::Boundary {
                        allowed: Vec::new(),
                        propagate_to_parent: false,
                        is_lambda: false,
                        enclosing_span: None,
                    });
                    if !self.check_block(block, true) {
                        static_alive = false;
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::REACHABILITY,
                                block.span,
                                "initializer must be able to complete normally",
                            )
                            .with_help(
                                "remove the unconditional `throw` so the static initializer can finish",
                            ),
                        );
                    }
                    let _ = self.exc_scopes.pop();
                    static_da = self.da.clone();
                    static_du = self.du.clone();
                }
                _ => {}
            }
        }
        if static_alive {
            for (id, name, span) in &blank_static_finals {
                if !static_da.contains(*id) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::FLOW,
                            *span,
                            format!("variable {name} might not have been initialized"),
                        )
                        .with_help(format!(
                            "initialize `static final` field `{name}` at its declaration or in a `static {{ ... }}` block"
                        )),
                    );
                }
            }
        }

        for member in members {
            self.da = saved_da.clone();
            self.du = saved_du.clone();
            match member {
                MemberDecl::Field(_)
                | MemberDecl::Initializer { .. }
                | MemberDecl::CompactConstructor(_)
                | MemberDecl::Empty(_)
                | MemberDecl::Error(_) => {}
                MemberDecl::Method(m) => {
                    if let Some(body) = &m.body {
                        // In a regular method of a nested/local class, all blank final fields
                        // of this class are already definitely assigned (JLS §16).
                        for &(id, _, _) in &blank_instance_finals {
                            self.da.insert(id);
                        }
                        for &(id, _, _) in &blank_static_finals {
                            self.da.insert(id);
                        }
                        let is_void = matches!(m.return_type, TypeRef::Void(_));
                        let allowed = self
                            .sema
                            .member_throws
                            .get(&m.span)
                            .cloned()
                            .unwrap_or_default();
                        self.exc_scopes.push(ExceptionScope::Boundary {
                            allowed,
                            propagate_to_parent: false,
                            is_lambda: false,
                            enclosing_span: Some(m.name.span),
                        });
                        for p in &m.params {
                            self.declare_var(
                                p.name.name,
                                p.name.span,
                                p.modifiers.flags.contains(ModifierFlags::FINAL),
                                false,
                                false,
                                true,
                            );
                        }
                        let saved_saw_err = self.saw_error_stmt;
                        self.saw_error_stmt = false;
                        let pushed = self.push_suppress_annotations(&m.modifiers.annotations);
                        let completes_normally = self.check_block(body, true);
                        if pushed {
                            let _ = self.suppressed_warnings.pop();
                        }
                        if !is_void && completes_normally && !self.saw_error_stmt {
                            let end = body.span.range.end;
                            let closing_span = Span::new(
                                body.span.file,
                                crate::span::TextRange::new(end.saturating_sub(1), end),
                            );
                            let ret_str = format_type_ref(&m.return_type);
                            let mut diag = Diagnostic::error(
                                DiagnosticCode::MISSING_RETURN,
                                closing_span,
                                "missing return statement",
                            )
                            .with_help(format!(
                                "ensure every control-flow path returns a value of type `{ret_str}` or throws an exception"
                            ));
                            let ret_span = m.return_type.span();
                            if !ret_span.file.is_synthetic() && ret_span != closing_span {
                                diag = diag.with_label(Label::secondary(
                                    ret_span,
                                    format!("expected return value of type `{ret_str}` because of this return type"),
                                ));
                            }
                            self.diagnostics.push(diag);
                        }
                        self.saw_error_stmt = saved_saw_err;
                        let _ = self.exc_scopes.pop();
                    }
                }
                MemberDecl::Constructor(c) => {
                    let mut has_explicit_call = false;
                    let mut delegates_to_this = false;
                    for &sid in self.arena.stmt_list(c.body.stmts) {
                        if let Stmt::ExplicitConstructorCall(call) = self.arena.stmt(sid) {
                            has_explicit_call = true;
                            if !call.is_super {
                                delegates_to_this = true;
                            }
                            break;
                        }
                    }
                    self.da = saved_da.clone();
                    self.du = saved_du.clone();
                    let var_count = self.vars.len();
                    for &(id, _, _) in &blank_instance_finals {
                        if delegates_to_this {
                            self.da.insert(id);
                            self.du.remove(id, var_count);
                        } else if has_explicit_call {
                            self.da.remove(id, var_count);
                            self.du.insert(id);
                        } else {
                            if pure_inst_da.contains(id) {
                                self.da.insert(id);
                            } else {
                                self.da.remove(id, var_count);
                            }
                            if pure_inst_du.contains(id) {
                                self.du.insert(id);
                            } else {
                                self.du.remove(id, var_count);
                            }
                        }
                    }
                    if !delegates_to_this && has_explicit_call && !blank_instance_finals.is_empty()
                    {
                        self.pending_inst_init = Some(PendingInstInit {
                            fields: blank_instance_finals
                                .iter()
                                .map(|&(id, name, span)| (id, id, name, span))
                                .collect(),
                            da: pure_inst_da.clone(),
                            du: pure_inst_du.clone(),
                            written: inst_written.clone(),
                            already_reported: inst_reported.clone(),
                        });
                    }
                    for &(id, _, _) in &blank_static_finals {
                        self.da.insert(id);
                    }
                    let allowed = self
                        .sema
                        .member_throws
                        .get(&c.span)
                        .cloned()
                        .unwrap_or_default();
                    self.exc_scopes.push(ExceptionScope::Boundary {
                        allowed,
                        propagate_to_parent: false,
                        is_lambda: false,
                        enclosing_span: Some(c.name.span),
                    });
                    if !has_explicit_call
                        && let Some(super_throws) = self
                            .sema
                            .implicit_super_throws
                            .get(&(nested_sym, c.name.span))
                    {
                        for ex in super_throws {
                            self.record_thrown_exception_with_origin(
                                ex,
                                c.name.span,
                                Some("thrown by implicit `super()` constructor call".to_string()),
                            );
                        }
                    }
                    for p in &c.params {
                        self.declare_var(
                            p.name.name,
                            p.name.span,
                            p.modifiers.flags.contains(ModifierFlags::FINAL),
                            false,
                            false,
                            true,
                        );
                    }
                    let pushed = self.push_suppress_annotations(&c.modifiers.annotations);
                    if inst_alive && !delegates_to_this {
                        self.ctor_blank_finals.clone_from(&blank_instance_finals);
                    }
                    let completes = self.check_block(&c.body, true);
                    self.pending_inst_init = None;
                    self.ctor_blank_finals.clear();
                    if pushed {
                        let _ = self.suppressed_warnings.pop();
                    }
                    if completes && inst_alive && !delegates_to_this {
                        for (id, name, span) in &blank_instance_finals {
                            if !self.da.contains(*id) {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::FLOW,
                                        *span,
                                        format!("variable {name} might not have been initialized"),
                                    )
                                    .with_help(format!(
                                        "assign `final` field `{name}` in every non-delegating constructor or at its declaration"
                                    )),
                                );
                            }
                        }
                    }
                    let _ = self.exc_scopes.pop();
                }
                MemberDecl::Type(nested) => {
                    self.check_local_type_flow(nested, Some(nested_name));
                }
            }
        }

        self.scope_depth -= 1;
        self.inner_capture_kind = saved_kind;
        self.current_stmt_span = saved_stmt_span;
        self.throws_insert = saved_throws_insert;
        self.enclosing_method_span = saved_enclosing_method;
        self.reported_already_assigned = saved_reported_already;
        self.reachable_writes = saved_reachable_writes;
        self.guard_var_limit = saved_guard_limit;
        self.pending_inst_init = saved_pending_inst;
        self.ctor_blank_finals = saved_ctor_finals;
        self.flow_targets = saved_targets;
        self.da = saved_da;
        self.du = saved_du;
        self.current_class = saved_class;
    }
}

fn collect_suppress_warnings(
    arena: &AstArena,
    anns: &[crate::ast::Annotation],
) -> AHashSet<String> {
    fn collect_val(
        arena: &AstArena,
        val: &crate::ast::AnnotationValue,
        out: &mut AHashSet<String>,
    ) {
        match val {
            crate::ast::AnnotationValue::Expr(e) => {
                if let ExprKind::Literal(crate::ast::Literal::String(id)) = arena.expr(*e).kind {
                    out.insert(String::from_utf16_lossy(arena.string(id)));
                }
            }
            crate::ast::AnnotationValue::Array(items, _) => {
                for item in items {
                    collect_val(arena, item, out);
                }
            }
            crate::ast::AnnotationValue::Annotation(_) => {}
        }
    }
    let mut out = AHashSet::new();
    for ann in anns {
        if ann.name.parts.last().map(|p| p.name.as_str()) == Some("SuppressWarnings") {
            for arg in &ann.args {
                collect_val(arena, &arg.value, &mut out);
            }
        }
    }
    out
}

fn intersect_opt(slot: &mut Option<VarSet>, val: &VarSet) {
    match slot {
        None => *slot = Some(val.clone()),
        Some(existing) => existing.intersect_with(val),
    }
}

fn strip_parens(arena: &AstArena, mut id: ExprId) -> ExprId {
    while let ExprKind::Paren(inner) = arena.expr(id).kind {
        id = inner;
    }
    id
}

/// Collect the checked exceptions thrown by 0-arg `close()` on a try-with-resources static type.
fn collect_close_throws(symbols: &SymbolTable, res_ty: &Type) -> Vec<Type> {
    match res_ty {
        Type::Class(ct) => {
            for cand in symbols.collect_methods(ct, "close") {
                if cand.subst_params.is_empty() && !cand.symbol.is_static() {
                    return cand
                        .subst_throws
                        .into_iter()
                        .filter(|t| is_checked_exception(symbols, t))
                        .collect();
                }
            }
            Vec::new()
        }
        Type::TypeVar(tv) => collect_close_throws(symbols, &tv.upper_bound),
        Type::Intersection(parts) => {
            let mut per_part: Vec<Vec<Type>> = Vec::new();
            for p in parts.iter() {
                if let Type::Class(ct) = p
                    && symbols
                        .collect_methods(ct, "close")
                        .iter()
                        .any(|c| c.subst_params.is_empty() && !c.symbol.is_static())
                {
                    per_part.push(collect_close_throws(symbols, p));
                }
            }
            intersect_all_throws(symbols, &per_part)
        }
        _ => Vec::new(),
    }
}

/// Intersect `throws` lists across multiple declarations (every returned exception is covered by
/// EVERY list in `lists`). Returns empty if `lists` is empty or any list is empty.
fn intersect_all_throws(symbols: &SymbolTable, lists: &[Vec<Type>]) -> Vec<Type> {
    if lists.is_empty() || lists.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    if let [only] = lists {
        return only.clone();
    }
    let mut out = Vec::new();
    for list in lists {
        for ex in list {
            if lists
                .iter()
                .all(|other| is_exception_covered(symbols, ex, other))
                && !out.contains(ex)
            {
                out.push(ex.clone());
            }
        }
    }
    out
}

fn override_allows_checked_exception(
    symbols: &SymbolTable,
    class_name: &str,
    method_span: Span,
    exc_ty: &Type,
) -> bool {
    let Some(cls) = symbols.get_class(class_name) else {
        return true;
    };
    let Some(ms) = cls.methods.iter().find(|m| m.span == method_span) else {
        return true;
    };
    if ms.is_static() || ms.is_private() || ms.is_constructor() {
        return true;
    }
    let erased_params: Vec<Type> = ms.params.iter().map(Type::erasure).collect();
    let mut visited = AHashSet::new();
    let mut queue = std::collections::VecDeque::new();
    if let Some(Type::Class(sc)) = &cls.super_class {
        queue.push_back(sc.internal_name);
    }
    for iface in &cls.interfaces {
        if let Type::Class(ic) = iface {
            queue.push_back(ic.internal_name);
        }
    }
    while let Some(sym) = queue.pop_front() {
        if !visited.insert(sym) {
            continue;
        }
        let Some(sup) = symbols.get_class_sym(sym) else {
            continue;
        };
        for sup_m in &sup.methods {
            if sup_m.name == ms.name
                && !sup_m.is_static()
                && !sup_m.is_private()
                && !sup_m.is_constructor()
                && sup_m.params.len() == erased_params.len()
                && sup_m
                    .params
                    .iter()
                    .zip(&erased_params)
                    .all(|(a, b)| a.erasure() == *b)
                && !is_exception_covered(symbols, exc_ty, &sup_m.throws)
            {
                return false;
            }
        }
        if let Some(Type::Class(sc)) = &sup.super_class {
            queue.push_back(sc.internal_name);
        }
        for iface in &sup.interfaces {
            if let Type::Class(ic) = iface {
                queue.push_back(ic.internal_name);
            }
        }
    }
    true
}

fn short_exception_name(symbols: &SymbolTable, file: crate::span::FileId, fqn: &str) -> String {
    if let Some(simple) = fqn.strip_prefix("java.lang.")
        && !simple.contains('.')
    {
        return simple.to_string();
    }
    let internal = fqn.replace('.', "/");
    if let Some(sc) = symbols.import_scopes.get(&file) {
        if let Some((simple, _)) = sc
            .single_types
            .iter()
            .find(|(_, target)| *target == &internal)
        {
            return simple.clone();
        }
        if let Some((pkg, simple)) = internal.rsplit_once('/')
            && (pkg == sc.package || sc.on_demand_packages.iter().any(|p| p == pkg))
        {
            return simple.to_string();
        }
    }
    fqn.to_string()
}

fn format_type_ref(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Primitive { kind, .. } => Type::Primitive(*kind).to_string(),
        TypeRef::Void(_) => "void".to_string(),
        TypeRef::Var(_) => "var".to_string(),
        TypeRef::Error(_) => "<error>".to_string(),
        TypeRef::Array { element, .. } => format!("{}[]", format_type_ref(element)),
        TypeRef::Named { segments, .. } => segments
            .iter()
            .map(|seg| seg.name.name.as_str())
            .collect::<Vec<_>>()
            .join("."),
        TypeRef::Intersection(bounds, _) => bounds
            .iter()
            .map(format_type_ref)
            .collect::<Vec<_>>()
            .join(" & "),
        TypeRef::Union(alts, _) => alts
            .iter()
            .map(format_type_ref)
            .collect::<Vec<_>>()
            .join(" | "),
        TypeRef::Wildcard { .. } => "?".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varset_large_and_top_operations() {
        let mut s = VarSet::empty();
        s.insert(0);
        s.insert(70); // promotes Small -> Large
        s.insert(130); // resizes Large
        assert!(s.contains(0) && s.contains(70) && s.contains(130));

        let mut top = VarSet::Top;
        top.remove(70, 75); // Top -> Large with rem != 0
        assert!(!top.contains(70) && top.contains(0) && top.contains(74));

        let mut top64 = VarSet::Top;
        top64.remove(1, 64); // Top -> Small with count == 64
        assert!(!top64.contains(1) && top64.contains(63));

        // Large & Small intersection
        let mut lg = s.clone();
        let mut sm = VarSet::empty();
        sm.insert(0);
        lg.intersect_with(&sm);
        assert!(lg.contains(0) && !lg.contains(70));

        // Unions: Small | Top, Small | Large, Large | Small, Large | Large (grow)
        let mut u1 = VarSet::empty();
        u1.union_with(&VarSet::Top);
        assert!(u1.contains(500));

        let mut u2 = VarSet::empty();
        u2.insert(2);
        u2.union_with(&s);
        assert!(u2.contains(2) && u2.contains(130));

        let mut u3 = s.clone();
        u3.union_with(&sm);
        assert!(u3.contains(0) && u3.contains(130));

        let mut u4 = VarSet::empty();
        u4.insert(65);
        u4.union_with(&s);
        assert!(u4.contains(65) && u4.contains(130));
    }

    #[test]
    fn format_type_ref_all_variants() {
        let sp = Span::SYNTHETIC;
        assert_eq!(format_type_ref(&TypeRef::Void(sp)), "void");
        assert_eq!(format_type_ref(&TypeRef::Var(sp)), "var");
        assert_eq!(format_type_ref(&TypeRef::Error(sp)), "<error>");
        assert_eq!(
            format_type_ref(&TypeRef::Wildcard {
                annotations: Vec::new(),
                bound: None,
                span: sp,
            }),
            "?"
        );
        let prim = TypeRef::Primitive {
            kind: crate::ast::PrimitiveKind::Int,
            annotations: Vec::new(),
            span: sp,
        };
        let arr = TypeRef::Array {
            element: Box::new(prim.clone()),
            annotations: Vec::new(),
            span: sp,
        };
        assert_eq!(format_type_ref(&arr), "int[]");
        let named = TypeRef::Named {
            segments: vec![crate::ast::TypeSegment {
                annotations: Vec::new(),
                name: crate::ast::Ident {
                    name: Symbol::intern("Foo"),
                    span: sp,
                },
                type_args: None,
            }],
            span: sp,
        };
        assert_eq!(format_type_ref(&named), "Foo");
        assert_eq!(
            format_type_ref(&TypeRef::Intersection(
                vec![prim.clone(), named.clone()],
                sp
            )),
            "int & Foo"
        );
        assert_eq!(
            format_type_ref(&TypeRef::Union(vec![prim, named], sp)),
            "int | Foo"
        );
    }
}
