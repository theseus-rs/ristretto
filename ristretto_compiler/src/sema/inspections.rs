//! Extended IDE / Eclipse ECJ / `IntelliJ`-style dataflow and unused-symbol inspections.
//!
//! All checks in this module are gated behind opt-in extended lint categories (`-Xlint:unused`,
//! `-Xlint:null`, `-Xlint:constant-condition`, `-Xlint:resource-leak`, or `-Xlint:ide`) and are
//! never enabled by standard `-Xlint:all`, preserving 100% `OpenJDK` `javac` `-Werror` parity
//! during batch compilation while giving `Workspace` / `ristretto_lsp` rich IDE inspections.

use crate::ast::{
    Annotation, AstArena, BinaryOp, Block, CompilationUnit, CompilationUnitKind, ExprId, ExprKind,
    ImportKind, Literal, MemberDecl, ModifierFlags, Stmt, StmtId, SwitchArmBody, SwitchLabel,
    TryResource, TypeDecl, UnaryOp,
};
use crate::diagnostic::{
    Applicability, Diagnostic, DiagnosticBag, DiagnosticCode, DiagnosticDetail, Label, Suggestion,
    SuggestionEdit, UnusedKind,
};
use crate::intern::Symbol;
use crate::options::LintOptions;
use crate::sema::env::{Resolution, SymbolTable, UnitSema};
use crate::span::{SourceFile, Span, TextRange};
use crate::types::Type;
use crate::types::hierarchy::is_subtype;
use ahash::{AHashMap, AHashSet};

/// Run enabled Eclipse ECJ / `IntelliJ` inspections on a single [`CompilationUnit`].
pub fn check_inspections(
    unit: &CompilationUnit,
    file: &SourceFile,
    sema: &UnitSema,
    symbols: &SymbolTable,
    lint: &LintOptions,
    diagnostics: &mut DiagnosticBag,
) {
    if !lint.any_ide_enabled() {
        return;
    }

    let check_unused = lint.is_enabled("unused");
    let check_null = lint.is_enabled("null");
    let check_const_cond = lint.is_enabled("constant-condition");
    let check_resource_leak = lint.is_enabled("resource-leak");

    if check_unused {
        check_unused_imports(unit, file, diagnostics);
        check_unused_private_members(unit, sema, symbols, diagnostics);
    }

    if check_unused || check_null || check_const_cond || check_resource_leak {
        let cfg = InspectionConfig {
            unused: check_unused,
            null: check_null,
            constant_condition: check_const_cond,
            resource_leak: check_resource_leak,
        };
        check_unit_bodies(unit, file, sema, symbols, cfg, diagnostics);
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Compact per-category inspection enable flags"
)]
#[derive(Clone, Copy, Debug)]
struct InspectionConfig {
    unused: bool,
    null: bool,
    constant_condition: bool,
    resource_leak: bool,
}

fn suppress_set(arena: &AstArena, anns: &[Annotation]) -> AHashSet<String> {
    let mut set = AHashSet::new();
    for ann in anns {
        let name = ann.name.parts.last().map_or("", |p| p.name.as_str());
        if name != "SuppressWarnings" {
            continue;
        }
        for arg in &ann.args {
            collect_suppress_strings(arena, &arg.value, &mut set);
        }
    }
    set
}

fn collect_suppress_strings(
    arena: &AstArena,
    val: &crate::ast::AnnotationValue,
    out: &mut AHashSet<String>,
) {
    match val {
        crate::ast::AnnotationValue::Expr(id) => {
            if let ExprKind::Literal(Literal::String(s)) = &arena.expr(*id).kind {
                out.insert(String::from_utf16_lossy(arena.string(*s)).to_ascii_lowercase());
            }
        }
        crate::ast::AnnotationValue::Array(items, _) => {
            for item in items {
                collect_suppress_strings(arena, item, out);
            }
        }
        crate::ast::AnnotationValue::Annotation(_) => {}
    }
}

fn is_suppressed(scopes: &[AHashSet<String>], names: &[&str]) -> bool {
    scopes
        .iter()
        .any(|s| s.contains("all") || names.iter().any(|n| s.contains(&n.to_ascii_lowercase())))
}

// ---------------------------------------------------------------------------
// 1. Unused Imports (J0410)
// ---------------------------------------------------------------------------

fn check_unused_imports(
    unit: &CompilationUnit,
    file: &SourceFile,
    diagnostics: &mut DiagnosticBag,
) {
    if unit.imports.is_empty() {
        return;
    }
    let text = file.text.as_str();
    let first_import_start = unit
        .imports
        .first()
        .map_or(0, |imp| imp.span.range.start as usize);
    let last_import_end = unit
        .imports
        .last()
        .map_or(0, |imp| imp.span.range.end as usize);
    let mut used_words = collect_identifier_words(text.get(..first_import_start).unwrap_or(""));
    used_words.extend(collect_identifier_words(
        text.get(last_import_end..).unwrap_or(""),
    ));
    let mut seen_imports: AHashSet<String> = AHashSet::new();

    for imp in &unit.imports {
        let dotted = imp.name.to_dotted();
        let is_duplicate = !seen_imports.insert(format!("{:?}:{dotted}", imp.kind));
        match imp.kind {
            ImportKind::SingleType | ImportKind::SingleStatic => {
                let simple = imp.name.parts.last().map_or("", |p| p.name.as_str());
                let is_implicit_lang = imp.kind == ImportKind::SingleType
                    && dotted
                        .strip_prefix("java.lang.")
                        .is_some_and(|rest| !rest.contains('.'));
                if is_duplicate || is_implicit_lang || !used_words.contains(simple) {
                    let remove_span = expand_line_removal_span(file, imp.span);
                    let reason = if is_duplicate {
                        format!("duplicate import `{dotted}`")
                    } else if is_implicit_lang {
                        format!(
                            "redundant import `{dotted}` (`java.lang.*` is imported implicitly)"
                        )
                    } else {
                        format!("unused import `{dotted}`")
                    };
                    diagnostics.push(
                        Diagnostic::warning_with_code(
                            DiagnosticCode::UNUSED_IMPORT,
                            Some("unused"),
                            imp.span,
                            reason,
                        )
                        .with_detail_info(DiagnosticDetail::UnusedSymbol {
                            kind: UnusedKind::Import,
                            name: dotted.clone(),
                        })
                        .with_help(format!("remove unused import `{dotted}`"))
                        .with_suggestion(Suggestion::new(
                            remove_span,
                            "",
                            format!("remove unused import `{dotted}`"),
                            Applicability::MachineApplicable,
                        )),
                    );
                }
            }
            ImportKind::TypeOnDemand | ImportKind::StaticOnDemand | ImportKind::Module => {
                if is_duplicate {
                    let remove_span = expand_line_removal_span(file, imp.span);
                    diagnostics.push(
                        Diagnostic::warning_with_code(
                            DiagnosticCode::UNUSED_IMPORT,
                            Some("unused"),
                            imp.span,
                            format!("duplicate import `{dotted}`"),
                        )
                        .with_detail_info(DiagnosticDetail::UnusedSymbol {
                            kind: UnusedKind::Import,
                            name: dotted.clone(),
                        })
                        .with_help(format!("remove duplicate import `{dotted}`"))
                        .with_suggestion(Suggestion::new(
                            remove_span,
                            "",
                            format!("remove duplicate import `{dotted}`"),
                            Applicability::MachineApplicable,
                        )),
                    );
                }
            }
        }
    }
}

fn collect_identifier_words(text: &str) -> AHashSet<&str> {
    let mut words = AHashSet::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = text.get(i..).and_then(|s| s.chars().next()).unwrap_or('\0');
        if ch.is_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let c = text.get(i..).and_then(|s| s.chars().next()).unwrap_or('\0');
                if c.is_alphanumeric() || c == '_' || c == '$' {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            if let Some(word) = text.get(start..i) {
                words.insert(word);
            }
        } else {
            i += ch.len_utf8().max(1);
        }
    }
    words
}

fn expand_line_removal_span(file: &SourceFile, span: Span) -> Span {
    let bytes = file.text.as_bytes();
    let mut start = span.range.start as usize;
    let mut end = span.range.end as usize;
    while start > 0 && matches!(bytes.get(start - 1), Some(b' ' | b'\t')) {
        start -= 1;
    }
    let at_line_start = start == 0 || matches!(bytes.get(start - 1), Some(b'\n' | b'\r'));
    if at_line_start {
        if bytes.get(end) == Some(&b'\r') && bytes.get(end + 1) == Some(&b'\n') {
            end += 2;
        } else if bytes.get(end) == Some(&b'\n') {
            end += 1;
        }
    }
    Span::new(
        span.file,
        TextRange::new(
            u32::try_from(start).unwrap_or(span.range.start),
            u32::try_from(end).unwrap_or(span.range.end),
        ),
    )
}

// ---------------------------------------------------------------------------
// 2. Unused Private Fields & Methods (J0412)
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "Checks unused private fields and methods while skipping serialization hooks and suppressed scopes"
)]
fn check_unused_private_members(
    unit: &CompilationUnit,
    sema: &UnitSema,
    symbols: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    fn walk_type_decl(
        decl: &TypeDecl,
        arena: &AstArena,
        inherited: &[AHashSet<String>],
        check_members: &impl Fn(&[MemberDecl], &[AHashSet<String>], &mut DiagnosticBag),
        diagnostics: &mut DiagnosticBag,
    ) {
        let (anns, members) = match decl {
            TypeDecl::Class(c) => (c.modifiers.annotations.as_slice(), c.members.as_slice()),
            TypeDecl::Enum(e) => (e.modifiers.annotations.as_slice(), e.members.as_slice()),
            TypeDecl::Record(r) => (r.modifiers.annotations.as_slice(), r.members.as_slice()),
            TypeDecl::Interface(i) => (i.modifiers.annotations.as_slice(), i.members.as_slice()),
            TypeDecl::Annotation(_) | TypeDecl::Error(_) => return,
        };
        let mut scopes = inherited.to_vec();
        let local = suppress_set(arena, anns);
        if !local.is_empty() {
            scopes.push(local);
        }
        check_members(members, &scopes, diagnostics);
        for member in members {
            if let MemberDecl::Type(nested) = member {
                walk_type_decl(nested, arena, &scopes, check_members, diagnostics);
            }
        }
    }

    let mut used_decl_spans: AHashSet<Span> = AHashSet::new();
    for res in sema.resolutions_slice() {
        match res {
            Resolution::Field { decl_span, .. } => {
                used_decl_spans.insert(*decl_span);
            }
            Resolution::Method(m) => {
                used_decl_spans.insert(m.decl_span);
            }
            _ => {}
        }
    }
    for target in sema.method_ref_targets.values() {
        if let Some(cls) = symbols.get_class(&target.owner) {
            for ms in &cls.methods {
                if ms.name.as_str() == target.method_name
                    && ms.descriptor.as_str() == target.method_descriptor
                {
                    used_decl_spans.insert(ms.span);
                }
            }
        }
    }

    let check_members = |members: &[MemberDecl],
                         suppressed: &[AHashSet<String>],
                         diagnostics: &mut DiagnosticBag| {
        for member in members {
            match member {
                MemberDecl::Field(f)
                    if f.modifiers.flags.contains(ModifierFlags::PRIVATE)
                        && f.modifiers.annotations.is_empty()
                        && f.declarators.len() == 1 =>
                {
                    let Some(decl) = f.declarators.first() else {
                        continue;
                    };
                    let name = decl.name.name.as_str();
                    if matches!(name, "serialVersionUID" | "serialPersistentFields")
                        || is_suppressed(suppressed, &["unused"])
                    {
                        continue;
                    }
                    if !used_decl_spans.contains(&decl.name.span) {
                        diagnostics.push(
                            Diagnostic::warning_with_code(
                                DiagnosticCode::UNUSED_PRIVATE_MEMBER,
                                Some("unused"),
                                decl.name.span,
                                format!("private field `{name}` is never used"),
                            )
                            .with_detail_info(DiagnosticDetail::UnusedSymbol {
                                kind: UnusedKind::PrivateField,
                                name: name.to_string(),
                            })
                            .with_help(format!("remove unused private field `{name}`"))
                            .with_suggestion(Suggestion::new(
                                f.span,
                                "",
                                format!("remove unused private field `{name}`"),
                                Applicability::MaybeIncorrect,
                            )),
                        );
                    }
                }
                MemberDecl::Method(m)
                    if m.modifiers.flags.contains(ModifierFlags::PRIVATE)
                        && m.modifiers.annotations.is_empty() =>
                {
                    let name = m.name.name.as_str();
                    if matches!(
                        name,
                        "writeObject"
                            | "readObject"
                            | "readObjectNoData"
                            | "writeReplace"
                            | "readResolve"
                    ) || is_suppressed(suppressed, &["unused"])
                    {
                        continue;
                    }
                    if !used_decl_spans.contains(&m.name.span) {
                        diagnostics.push(
                            Diagnostic::warning_with_code(
                                DiagnosticCode::UNUSED_PRIVATE_MEMBER,
                                Some("unused"),
                                m.name.span,
                                format!("private method `{name}` is never used"),
                            )
                            .with_detail_info(DiagnosticDetail::UnusedSymbol {
                                kind: UnusedKind::PrivateMethod,
                                name: name.to_string(),
                            })
                            .with_help(format!("remove unused private method `{name}`"))
                            .with_suggestion(Suggestion::new(
                                m.span,
                                "",
                                format!("remove unused private method `{name}`"),
                                Applicability::MaybeIncorrect,
                            )),
                        );
                    }
                }
                _ => {}
            }
        }
    };

    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                walk_type_decl(decl, &unit.arena, &[], &check_members, diagnostics);
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            check_members(members, &[], diagnostics);
        }
        CompilationUnitKind::Modular(_) => {}
    }
}

// ---------------------------------------------------------------------------
// 3. Method-Body Dataflow Inspections:
//    - Unused local variables (J0411)
//    - Null dereference / @Nullable tracking (J0420)
//    - Constant conditions & redundant null checks (J0421 / J0422)
//    - Unclosed AutoCloseable resource leaks (J0423)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NullState {
    Unknown,
    AlwaysNull,
    Nullable,
    NonNull,
}

type NullRefinementPair = (Option<(Span, NullState)>, Option<(Span, NullState)>);

impl NullState {
    const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::AlwaysNull, Self::AlwaysNull) => Self::AlwaysNull,
            (Self::NonNull, Self::NonNull) => Self::NonNull,
            (Self::AlwaysNull, Self::NonNull | Self::Nullable | Self::Unknown)
            | (Self::NonNull | Self::Nullable | Self::Unknown, Self::AlwaysNull)
            | (Self::Nullable, _)
            | (_, Self::Nullable) => Self::Nullable,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Tracks per-local flags for unused-local and resource-leak inspections"
)]
#[derive(Clone, Debug)]
struct LocalMeta {
    name: Symbol,
    decl_span: Span,
    stmt_span: Option<Span>,
    read_count: usize,
    has_assignment: bool,
    is_param_or_catch: bool,
    side_effect_free_init: bool,
    is_resource: bool,
    resource_type: Option<String>,
    resource_handled: bool,
}

struct BodyInspector<'a> {
    arena: &'a AstArena,
    file: &'a SourceFile,
    sema: &'a UnitSema,
    symbols: &'a SymbolTable,
    cfg: InspectionConfig,
    suppressed: Vec<AHashSet<String>>,
    diagnostics: &'a mut DiagnosticBag,
    locals: AHashMap<Span, LocalMeta>,
    null_state: AHashMap<Span, NullState>,
    reported_null_spans: AHashSet<Span>,
    in_loop_cond: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "Walks all method, constructor, initializer, and nested type bodies in a compilation unit"
)]
fn check_unit_bodies(
    unit: &CompilationUnit,
    file: &SourceFile,
    sema: &UnitSema,
    symbols: &SymbolTable,
    cfg: InspectionConfig,
    diagnostics: &mut DiagnosticBag,
) {
    #[expect(
        clippy::too_many_arguments,
        reason = "Recursive AST member walk forwards read-only unit context and diagnostic sink"
    )]
    fn walk_members(
        members: &[MemberDecl],
        arena: &AstArena,
        file: &SourceFile,
        sema: &UnitSema,
        symbols: &SymbolTable,
        cfg: InspectionConfig,
        inherited: &[AHashSet<String>],
        diagnostics: &mut DiagnosticBag,
    ) {
        for member in members {
            match member {
                MemberDecl::Method(m) => {
                    if let Some(body) = &m.body {
                        let mut scopes = inherited.to_vec();
                        let local = suppress_set(arena, &m.modifiers.annotations);
                        if !local.is_empty() {
                            scopes.push(local);
                        }
                        let mut inspector = BodyInspector::new(
                            arena,
                            file,
                            sema,
                            symbols,
                            cfg,
                            scopes,
                            diagnostics,
                        );
                        for p in &m.params {
                            let state = null_state_from_annotations(&p.modifiers.annotations);
                            inspector.register_param(p.name.name, p.name.span, state);
                        }
                        inspector.inspect_block(body);
                        inspector.finish();
                    }
                }
                MemberDecl::Constructor(c) => {
                    let mut scopes = inherited.to_vec();
                    let local = suppress_set(arena, &c.modifiers.annotations);
                    if !local.is_empty() {
                        scopes.push(local);
                    }
                    let mut inspector =
                        BodyInspector::new(arena, file, sema, symbols, cfg, scopes, diagnostics);
                    for p in &c.params {
                        let state = null_state_from_annotations(&p.modifiers.annotations);
                        inspector.register_param(p.name.name, p.name.span, state);
                    }
                    inspector.inspect_block(&c.body);
                    inspector.finish();
                }
                MemberDecl::Initializer { block, .. } => {
                    let mut inspector = BodyInspector::new(
                        arena,
                        file,
                        sema,
                        symbols,
                        cfg,
                        inherited.to_vec(),
                        diagnostics,
                    );
                    inspector.inspect_block(block);
                    inspector.finish();
                }
                MemberDecl::Type(nested) => {
                    walk_type(
                        nested,
                        arena,
                        file,
                        sema,
                        symbols,
                        cfg,
                        inherited,
                        diagnostics,
                    );
                }
                _ => {}
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Recursive AST type walk forwards read-only unit context and diagnostic sink"
    )]
    fn walk_type(
        decl: &TypeDecl,
        arena: &AstArena,
        file: &SourceFile,
        sema: &UnitSema,
        symbols: &SymbolTable,
        cfg: InspectionConfig,
        inherited: &[AHashSet<String>],
        diagnostics: &mut DiagnosticBag,
    ) {
        let (anns, members) = match decl {
            TypeDecl::Class(c) => (c.modifiers.annotations.as_slice(), c.members.as_slice()),
            TypeDecl::Enum(e) => (e.modifiers.annotations.as_slice(), e.members.as_slice()),
            TypeDecl::Record(r) => (r.modifiers.annotations.as_slice(), r.members.as_slice()),
            TypeDecl::Interface(i) => (i.modifiers.annotations.as_slice(), i.members.as_slice()),
            TypeDecl::Annotation(_) | TypeDecl::Error(_) => return,
        };
        let mut scopes = inherited.to_vec();
        let local = suppress_set(arena, anns);
        if !local.is_empty() {
            scopes.push(local);
        }
        walk_members(
            members,
            arena,
            file,
            sema,
            symbols,
            cfg,
            &scopes,
            diagnostics,
        );
    }

    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                walk_type(
                    decl,
                    &unit.arena,
                    file,
                    sema,
                    symbols,
                    cfg,
                    &[],
                    diagnostics,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            walk_members(
                members,
                &unit.arena,
                file,
                sema,
                symbols,
                cfg,
                &[],
                diagnostics,
            );
        }
        CompilationUnitKind::Modular(_) => {}
    }
}

fn null_state_from_annotations(anns: &[Annotation]) -> NullState {
    for ann in anns {
        let simple = ann.name.parts.last().map_or("", |p| p.name.as_str());
        if matches!(
            simple,
            "Nullable" | "CheckForNull" | "PossiblyNull" | "NullAllowed"
        ) {
            return NullState::Nullable;
        }
        if matches!(simple, "NonNull" | "NotNull" | "Nonnull") {
            return NullState::NonNull;
        }
    }
    NullState::Unknown
}

fn is_leak_tracked_resource(symbols: &SymbolTable, ty: &Type) -> bool {
    let Type::Class(ct) = ty else {
        return false;
    };
    let name = ct.internal_name.as_str();
    // Exclude standard in-memory / non-leaking AutoCloseable types matching Eclipse ECJ / IntelliJ.
    if matches!(
        name,
        "java/io/ByteArrayInputStream"
            | "java/io/ByteArrayOutputStream"
            | "java/io/StringReader"
            | "java/io/StringWriter"
            | "java/io/CharArrayReader"
            | "java/io/CharArrayWriter"
            | "java/util/stream/Stream"
            | "java/util/stream/IntStream"
            | "java/util/stream/LongStream"
            | "java/util/stream/DoubleStream"
    ) {
        return false;
    }
    is_subtype(symbols, ty, &Type::class("java/lang/AutoCloseable"))
}

impl<'a> BodyInspector<'a> {
    fn new(
        arena: &'a AstArena,
        file: &'a SourceFile,
        sema: &'a UnitSema,
        symbols: &'a SymbolTable,
        cfg: InspectionConfig,
        suppressed: Vec<AHashSet<String>>,
        diagnostics: &'a mut DiagnosticBag,
    ) -> Self {
        Self {
            arena,
            file,
            sema,
            symbols,
            cfg,
            suppressed,
            diagnostics,
            locals: AHashMap::new(),
            null_state: AHashMap::new(),
            reported_null_spans: AHashSet::new(),
            in_loop_cond: false,
        }
    }

    fn register_param(&mut self, name: Symbol, span: Span, state: NullState) {
        self.locals.insert(
            span,
            LocalMeta {
                name,
                decl_span: span,
                stmt_span: None,
                read_count: 0,
                has_assignment: false,
                is_param_or_catch: true,
                side_effect_free_init: true,
                is_resource: false,
                resource_type: None,
                resource_handled: true,
            },
        );
        self.null_state.insert(span, state);
    }

    fn inspect_block(&mut self, block: &Block) {
        for &stmt_id in self.arena.stmt_list(block.stmts) {
            self.inspect_stmt(stmt_id);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Flow-sensitive nullness, constant-condition, unused-local, and resource-leak walk across Java statements"
    )]
    fn inspect_stmt(&mut self, stmt_id: StmtId) {
        let stmt = self.arena.stmt(stmt_id);
        match stmt {
            Stmt::Block(b) => self.inspect_block(b),
            Stmt::Empty(_)
            | Stmt::Error(_)
            | Stmt::Break { .. }
            | Stmt::Continue { .. }
            | Stmt::LocalType(_) => {}
            Stmt::LocalVar(id, stmt_span) => {
                let lv = self.arena.local_var(*id);
                let ann_state = null_state_from_annotations(&lv.modifiers.annotations);
                let single_decl = lv.declarators.len() == 1;
                for decl in &lv.declarators {
                    let init_state = if let Some(init) = decl.init {
                        self.inspect_expr(init, false)
                    } else {
                        NullState::Unknown
                    };
                    let state =
                        if ann_state != NullState::Unknown && init_state == NullState::Unknown {
                            ann_state
                        } else if init_state != NullState::Unknown {
                            init_state
                        } else {
                            ann_state
                        };
                    let decl_ty = self.sema.get_local_decl_type(decl.name.span);
                    let is_res = self.cfg.resource_leak
                        && decl.init.is_some_and(|e| {
                            !matches!(self.arena.expr(e).kind, ExprKind::Literal(Literal::Null))
                        })
                        && decl_ty.is_some_and(|ty| is_leak_tracked_resource(self.symbols, ty));
                    let side_effect_free = decl.init.is_none_or(|e| {
                        matches!(
                            self.arena.expr(e).kind,
                            ExprKind::Literal(_) | ExprKind::Ident(_) | ExprKind::This(_)
                        )
                    });
                    self.locals.insert(
                        decl.name.span,
                        LocalMeta {
                            name: decl.name.name,
                            decl_span: decl.name.span,
                            stmt_span: single_decl.then_some(*stmt_span),
                            read_count: 0,
                            has_assignment: false,
                            is_param_or_catch: decl.name.name.as_str() == "_",
                            side_effect_free_init: side_effect_free,
                            is_resource: is_res,
                            resource_type: is_res
                                .then(|| decl_ty.map(ToString::to_string))
                                .flatten(),
                            resource_handled: !is_res,
                        },
                    );
                    self.null_state.insert(decl.name.span, state);
                }
            }
            Stmt::Expr(expr, _) => {
                let _ = self.inspect_expr(*expr, false);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let _ = self.inspect_expr(*cond, false);
                self.check_condition_constness(*cond);
                let before = self.null_state.clone();
                let (then_ref, else_ref) = self.extract_null_refinements(*cond);

                // Then branch
                if let Some((span, st)) = then_ref {
                    self.null_state.insert(span, st);
                }
                self.inspect_stmt(*then_branch);
                let after_then = self.null_state.clone();
                let then_diverges = stmt_obviously_diverges(self.arena, *then_branch);

                // Else branch
                self.null_state = before;
                if let Some((span, st)) = else_ref {
                    self.null_state.insert(span, st);
                }
                let else_diverges = if let Some(eb) = else_branch {
                    self.inspect_stmt(*eb);
                    stmt_obviously_diverges(self.arena, *eb)
                } else {
                    false
                };

                // Join branch nullness states (respecting early-return null guards like
                // `if (x == null) return;` -> `x` is NonNull afterwards!).
                if then_diverges && !else_diverges {
                    // Keep `self.null_state` (the else-path state!)
                } else if else_diverges && !then_diverges {
                    self.null_state = after_then;
                } else {
                    for (k, v) in after_then {
                        let merged = self
                            .null_state
                            .get(&k)
                            .copied()
                            .map_or(v, |other| v.join(other));
                        self.null_state.insert(k, merged);
                    }
                }
            }
            Stmt::While { cond, body, .. } => {
                // Invalidate modified variables before inspecting loop condition/body.
                self.widen_null_states_for_loop();
                let prev_loop = self.in_loop_cond;
                self.in_loop_cond = true;
                let _ = self.inspect_expr(*cond, false);
                self.in_loop_cond = prev_loop;
                let (true_ref, _) = self.extract_null_refinements(*cond);
                if let Some((span, st)) = true_ref {
                    self.null_state.insert(span, st);
                }
                self.inspect_stmt(*body);
                self.widen_null_states_for_loop();
            }
            Stmt::DoWhile { body, cond, .. } => {
                self.widen_null_states_for_loop();
                self.inspect_stmt(*body);
                let prev_loop = self.in_loop_cond;
                self.in_loop_cond = true;
                let _ = self.inspect_expr(*cond, false);
                self.in_loop_cond = prev_loop;
                self.widen_null_states_for_loop();
            }
            Stmt::For(f) => {
                if let Some(init) = &f.init {
                    match init {
                        crate::ast::ForInit::LocalVar(lv) => {
                            for decl in &lv.declarators {
                                let st = decl
                                    .init
                                    .map_or(NullState::Unknown, |e| self.inspect_expr(e, false));
                                self.null_state.insert(decl.name.span, st);
                            }
                        }
                        crate::ast::ForInit::Exprs(list) => {
                            for &e in self.arena.expr_list(*list) {
                                let _ = self.inspect_expr(e, false);
                            }
                        }
                    }
                }
                self.widen_null_states_for_loop();
                if let Some(cond) = f.cond {
                    let prev_loop = self.in_loop_cond;
                    self.in_loop_cond = true;
                    let _ = self.inspect_expr(cond, false);
                    self.in_loop_cond = prev_loop;
                }
                self.inspect_stmt(f.body);
                for &u in self.arena.expr_list(f.update) {
                    let _ = self.inspect_expr(u, false);
                }
                self.widen_null_states_for_loop();
            }
            Stmt::EnhancedFor(ef) => {
                let iter_st = self.inspect_expr(ef.iterable, true);
                self.check_deref_null(ef.iterable, iter_st, "for-each iterable expression");
                self.inspect_stmt(ef.body);
            }
            Stmt::Return { value, .. } => {
                if let Some(val) = value {
                    let _ = self.inspect_expr(*val, false);
                    self.mark_resource_transferred(*val);
                }
            }
            Stmt::Throw { value, .. } => {
                let st = self.inspect_expr(*value, true);
                self.check_deref_null(*value, st, "thrown exception");
            }
            Stmt::Synchronized(sync) => {
                let st = self.inspect_expr(sync.expr, true);
                self.check_deref_null(sync.expr, st, "`synchronized` monitor expression");
                self.inspect_block(&sync.body);
            }
            Stmt::Try(t) => {
                for res in &t.resources {
                    match res {
                        TryResource::VarDecl { name, init, .. } => {
                            let st = self.inspect_expr(*init, false);
                            self.null_state.insert(name.span, st);
                        }
                        TryResource::Expr(e) => {
                            let _ = self.inspect_expr(*e, false);
                            self.mark_resource_transferred(*e);
                        }
                    }
                }
                self.inspect_block(&t.body);
                for c in &t.catches {
                    self.null_state.insert(c.name.span, NullState::NonNull);
                    self.inspect_block(&c.body);
                }
                if let Some(fin) = &t.finally {
                    self.inspect_block(fin);
                }
            }
            Stmt::Switch(sw) => {
                self.inspect_switch(sw);
            }
            Stmt::Assert { cond, message, .. } => {
                let _ = self.inspect_expr(*cond, false);
                if let Some(msg) = message {
                    let _ = self.inspect_expr(*msg, false);
                }
                let (true_ref, _) = self.extract_null_refinements(*cond);
                if let Some((span, st)) = true_ref {
                    self.null_state.insert(span, st);
                }
            }
            Stmt::Labeled { stmt: inner, .. } => self.inspect_stmt(*inner),
            Stmt::Yield { value, .. } => {
                let _ = self.inspect_expr(*value, false);
                self.mark_resource_transferred(*value);
            }
            Stmt::ExplicitConstructorCall(call) => {
                if let Some(q) = call.qualifier {
                    let _ = self.inspect_expr(q, false);
                }
                for &a in self.arena.expr_list(call.args) {
                    let _ = self.inspect_expr(a, false);
                    self.mark_resource_transferred(a);
                }
            }
        }
    }

    fn inspect_switch(&mut self, sw: &crate::ast::SwitchBlock) {
        let sel_st = self.inspect_expr(sw.selector, false);
        let handles_null = sw
            .arms
            .iter()
            .any(|a| a.labels.iter().any(|l| matches!(l, SwitchLabel::Null(_))));
        if !handles_null && self.sema.get_type(sw.selector).is_reference() {
            self.check_deref_null(sw.selector, sel_st, "`switch` selector");
        }
        for arm in &sw.arms {
            if let Some(g) = arm.guard {
                let _ = self.inspect_expr(g, false);
            }
            match &arm.body {
                SwitchArmBody::Block(b) => self.inspect_block(b),
                SwitchArmBody::Stmts(list) => {
                    for &s in self.arena.stmt_list(*list) {
                        self.inspect_stmt(s);
                    }
                }
                SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                    let _ = self.inspect_expr(*e, false);
                }
            }
        }
    }

    fn widen_null_states_for_loop(&mut self) {
        for state in self.null_state.values_mut() {
            if *state == NullState::AlwaysNull {
                *state = NullState::Nullable;
            } else if *state == NullState::NonNull {
                *state = NullState::Unknown;
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Recursively tracks expression nullness, reads, dereferences, and resource handoffs"
    )]
    fn inspect_expr(&mut self, expr_id: ExprId, _deref_context: bool) -> NullState {
        crate::grow_stack(|| {
            let expr = self.arena.expr(expr_id);
            match &expr.kind {
                ExprKind::Literal(Literal::Null) => NullState::AlwaysNull,
                ExprKind::Literal(_)
                | ExprKind::This(_)
                | ExprKind::Super(_)
                | ExprKind::ClassLiteral(_)
                | ExprKind::Lambda(_)
                | ExprKind::MethodRef(_) => NullState::NonNull,
                ExprKind::Error => NullState::Unknown,
                ExprKind::Ident(_) => {
                    if let Some(Resolution::Local { decl_span, .. }) =
                        self.sema.get_resolution(expr_id)
                    {
                        if let Some(meta) = self.locals.get_mut(decl_span) {
                            meta.read_count += 1;
                        }
                        return self
                            .null_state
                            .get(decl_span)
                            .copied()
                            .unwrap_or(NullState::Unknown);
                    }
                    NullState::Unknown
                }
                ExprKind::Paren(inner) | ExprKind::Cast { expr: inner, .. } => {
                    self.inspect_expr(*inner, false)
                }
                ExprKind::FieldAccess { receiver, .. } => {
                    let recv_is_type = matches!(
                        self.sema.get_resolution(*receiver),
                        Some(Resolution::Type(_) | Resolution::Package(_))
                    );
                    let recv_st = self.inspect_expr(*receiver, !recv_is_type);
                    if !recv_is_type {
                        self.check_deref_null(*receiver, recv_st, "field access receiver");
                        if let Some(Resolution::Local { decl_span, .. }) =
                            self.sema.get_resolution(*receiver)
                        {
                            self.null_state.insert(*decl_span, NullState::NonNull);
                        }
                    }
                    NullState::Unknown
                }
                ExprKind::ArrayAccess { array, index } => {
                    let arr_st = self.inspect_expr(*array, true);
                    self.check_deref_null(*array, arr_st, "array reference");
                    let _ = self.inspect_expr(*index, false);
                    NullState::Unknown
                }
                ExprKind::MethodCall(call_id) => {
                    let call = self.arena.method_call(*call_id);
                    if let Some(recv) = call.receiver {
                        let recv_is_type = matches!(
                            self.sema.get_resolution(recv),
                            Some(Resolution::Type(_) | Resolution::Package(_))
                        );
                        let recv_st = self.inspect_expr(recv, !recv_is_type);
                        if !recv_is_type {
                            self.check_deref_null(recv, recv_st, "method call receiver");
                            if call.name.name.as_str() == "close" {
                                self.mark_resource_transferred(recv);
                            }
                            if let Some(Resolution::Local { decl_span, .. }) =
                                self.sema.get_resolution(recv)
                            {
                                self.null_state.insert(*decl_span, NullState::NonNull);
                            }
                        }
                    }
                    let args: Vec<ExprId> = self.arena.expr_list(call.args).to_vec();
                    for &a in &args {
                        let _ = self.inspect_expr(a, false);
                        self.mark_resource_transferred(a);
                    }
                    // Recognize `Objects.requireNonNull(x)` -> marks `x` NonNull and returns NonNull!
                    if call.name.name.as_str() == "requireNonNull"
                        && let Some(&first) = args.first()
                    {
                        if let Some(Resolution::Local { decl_span, .. }) =
                            self.sema.get_resolution(first)
                        {
                            self.null_state.insert(*decl_span, NullState::NonNull);
                        }
                        return NullState::NonNull;
                    }
                    NullState::Unknown
                }
                ExprKind::NewClass(nc) => {
                    if let Some(q) = nc.qualifier {
                        let q_st = self.inspect_expr(q, true);
                        self.check_deref_null(q, q_st, "enclosing instance qualifier");
                    }
                    for &a in self.arena.expr_list(nc.args) {
                        let _ = self.inspect_expr(a, false);
                        self.mark_resource_transferred(a);
                    }
                    NullState::NonNull
                }
                ExprKind::NewArray(na) => {
                    for &d in na.dims.iter().flatten() {
                        let _ = self.inspect_expr(d, false);
                    }
                    if let Some(init) = &na.initializer {
                        for &e in self.arena.expr_list(init.elements) {
                            let _ = self.inspect_expr(e, false);
                            self.mark_resource_transferred(e);
                        }
                    }
                    NullState::NonNull
                }
                ExprKind::ArrayInit(init) => {
                    for &e in self.arena.expr_list(init.elements) {
                        let _ = self.inspect_expr(e, false);
                        self.mark_resource_transferred(e);
                    }
                    NullState::NonNull
                }
                ExprKind::Assign { target, value, .. } => {
                    let val_st = self.inspect_expr(*value, false);
                    if let Some(Resolution::Local { decl_span, .. }) =
                        self.sema.get_resolution(*target)
                    {
                        if let Some(meta) = self.locals.get_mut(decl_span) {
                            meta.has_assignment = true;
                        }
                        self.null_state.insert(*decl_span, val_st);
                    } else {
                        let _ = self.inspect_expr(*target, false);
                        self.mark_resource_transferred(*value);
                    }
                    val_st
                }
                ExprKind::Unary { expr: inner, .. } => {
                    let _ = self.inspect_expr(*inner, false);
                    NullState::NonNull
                }
                ExprKind::Binary { op, left, right } => {
                    if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                        let lt = self.inspect_expr(*left, false);
                        let rt = self.inspect_expr(*right, false);
                        self.check_null_comparison(expr.span, *op, *left, lt, *right, rt);
                        return NullState::NonNull;
                    }
                    if matches!(op, BinaryOp::LogAnd | BinaryOp::LogOr) {
                        let _ = self.inspect_expr(*left, false);
                        let saved = self.null_state.clone();
                        let (true_ref, false_ref) = self.extract_null_refinements(*left);
                        let refinement = if *op == BinaryOp::LogAnd {
                            true_ref
                        } else {
                            false_ref
                        };
                        if let Some((span, st)) = refinement {
                            self.null_state.insert(span, st);
                        }
                        let _ = self.inspect_expr(*right, false);
                        self.null_state = saved;
                        return NullState::NonNull;
                    }
                    let _ = self.inspect_expr(*left, false);
                    let _ = self.inspect_expr(*right, false);
                    if *op == BinaryOp::Add && self.sema.get_type(expr_id).is_string() {
                        NullState::NonNull
                    } else {
                        NullState::Unknown
                    }
                }
                ExprKind::Conditional {
                    cond,
                    then_expr,
                    else_expr,
                } => {
                    let _ = self.inspect_expr(*cond, false);
                    self.check_condition_constness(*cond);
                    let saved = self.null_state.clone();
                    let (t_ref, f_ref) = self.extract_null_refinements(*cond);
                    if let Some((span, st)) = t_ref {
                        self.null_state.insert(span, st);
                    }
                    let t_st = self.inspect_expr(*then_expr, false);
                    self.null_state = saved.clone();
                    if let Some((span, st)) = f_ref {
                        self.null_state.insert(span, st);
                    }
                    let f_st = self.inspect_expr(*else_expr, false);
                    self.null_state = saved;
                    t_st.join(f_st)
                }
                ExprKind::InstanceOf(io) => {
                    let st = self.inspect_expr(io.expr, false);
                    if self.cfg.constant_condition
                        && !is_suppressed(
                            &self.suppressed,
                            &["constant-condition", "ConstantConditions"],
                        )
                        && st == NullState::AlwaysNull
                    {
                        self.diagnostics.push(
                            Diagnostic::warning_with_code(
                                DiagnosticCode::CONSTANT_CONDITION,
                                Some("constant-condition"),
                                expr.span,
                                "condition is always `false` (`null instanceof ...` is always `false`)",
                            )
                            .with_detail_info(DiagnosticDetail::ConstantCondition { value: false })
                            .with_help("simplify this expression or initialize the variable before testing `instanceof`"),
                        );
                    }
                    NullState::NonNull
                }
                ExprKind::Switch(sw) => {
                    self.inspect_switch(sw);
                    NullState::Unknown
                }
            }
        })
    }

    fn mark_resource_transferred(&mut self, expr_id: ExprId) {
        let inner = strip_parens(self.arena, expr_id);
        if let Some(Resolution::Local { decl_span, .. }) = self.sema.get_resolution(inner)
            && let Some(meta) = self.locals.get_mut(decl_span)
        {
            meta.resource_handled = true;
        }
    }

    fn check_deref_null(&mut self, target_expr: ExprId, state: NullState, context_desc: &str) {
        if !self.cfg.null || is_suppressed(&self.suppressed, &["null", "NullPointerException"]) {
            return;
        }
        if !matches!(state, NullState::AlwaysNull | NullState::Nullable) {
            return;
        }
        let span = self.arena.expr_span(target_expr);
        if span.file.is_synthetic() || !self.reported_null_spans.insert(span) {
            return;
        }
        let expr_desc = span
            .range
            .slice(self.file.text.as_str())
            .unwrap_or(context_desc)
            .to_string();
        let (msg, reason) = if state == NullState::AlwaysNull {
            (
                format!("dereferencing `{expr_desc}` will produce a `NullPointerException`"),
                "expression is known to be `null` at this point".to_string(),
            )
        } else {
            (
                format!("potential `NullPointerException`: `{expr_desc}` may be `null`"),
                "expression is `@Nullable` or may be `null` on some execution path".to_string(),
            )
        };
        let mut diag = Diagnostic::warning_with_code(
            DiagnosticCode::NULL_DEREFERENCE,
            Some("null"),
            span,
            msg,
        )
        .with_detail_info(DiagnosticDetail::NullDereference {
            expr_desc: expr_desc.clone(),
            reason: reason.clone(),
        })
        .with_note(reason)
        .with_help(format!(
            "check `{expr_desc} != null` before dereferencing or wrap with `java.util.Objects.requireNonNull({expr_desc})`"
        ));
        let is_bare_null_literal = matches!(
            self.arena.expr(strip_parens(self.arena, target_expr)).kind,
            ExprKind::Literal(Literal::Null)
        );
        if !is_bare_null_literal {
            let start_ins = Span::new(
                span.file,
                TextRange::new(span.range.start, span.range.start),
            );
            let end_ins = Span::new(span.file, TextRange::new(span.range.end, span.range.end));
            if let Some(sugg) = Suggestion::multi(
                vec![
                    SuggestionEdit::new(start_ins, "java.util.Objects.requireNonNull("),
                    SuggestionEdit::new(end_ins, ")"),
                ],
                format!("wrap `{expr_desc}` with `Objects.requireNonNull(...)`"),
                Applicability::MaybeIncorrect,
            ) {
                diag = diag.with_suggestion(sugg);
            }
        }
        self.diagnostics.push(diag);
    }

    fn check_null_comparison(
        &mut self,
        expr_span: Span,
        op: BinaryOp,
        left: ExprId,
        lt: NullState,
        right: ExprId,
        rt: NullState,
    ) {
        if !self.cfg.constant_condition
            || is_suppressed(
                &self.suppressed,
                &["constant-condition", "ConstantConditions"],
            )
        {
            return;
        }
        let (other_expr, other_state) = if matches!(
            self.arena.expr(strip_parens(self.arena, right)).kind,
            ExprKind::Literal(Literal::Null)
        ) {
            (left, lt)
        } else if matches!(
            self.arena.expr(strip_parens(self.arena, left)).kind,
            ExprKind::Literal(Literal::Null)
        ) {
            (right, rt)
        } else {
            return;
        };

        let known_val = match (other_state, op) {
            (NullState::AlwaysNull, BinaryOp::Eq) | (NullState::NonNull, BinaryOp::Ne) => {
                Some(true)
            }
            (NullState::AlwaysNull, BinaryOp::Ne) | (NullState::NonNull, BinaryOp::Eq) => {
                Some(false)
            }
            _ => None,
        };
        if let Some(val) = known_val {
            let state_desc = if other_state == NullState::AlwaysNull {
                "always `null`"
            } else {
                "never `null`"
            };
            let mut diag = Diagnostic::warning_with_code(
                DiagnosticCode::REDUNDANT_NULL_CHECK,
                Some("constant-condition"),
                expr_span,
                format!("redundant null check: condition is always `{val}` ({state_desc})"),
            )
            .with_detail_info(DiagnosticDetail::ConstantCondition { value: val })
            .with_help(format!(
                "replace this redundant null comparison with `{val}` or simplify the enclosing branch"
            ));
            // Replacing a loop condition with `true`/`false` can introduce a JLS §14.22
            // unreachable-statement compile error, and replacing a side-effecting expression
            // (e.g. `(s = init()) != null`) would drop the assignment.
            if !self.in_loop_cond && is_side_effect_free_expr(self.arena, other_expr) {
                diag = diag.with_suggestion(Suggestion::new(
                    expr_span,
                    if val { "true" } else { "false" },
                    format!("replace redundant null check with `{val}`"),
                    Applicability::MaybeIncorrect,
                ));
            }
            self.diagnostics.push(diag);
        }
    }

    fn check_condition_constness(&mut self, cond: ExprId) {
        if !self.cfg.constant_condition
            || is_suppressed(
                &self.suppressed,
                &["constant-condition", "ConstantConditions"],
            )
        {
            return;
        }
        let inner_id = strip_parens(self.arena, cond);
        let expr = self.arena.expr(inner_id);
        // Flag compile-time constant boolean conditions (e.g. `if (true)`, `if (false)`, `if (1 == 2)`).
        let const_bool = match &expr.kind {
            ExprKind::Literal(Literal::Bool(b)) => Some(*b),
            _ => match self.sema.get_const(inner_id) {
                Some(crate::sema::const_eval::ConstValue::Bool(b)) => Some(*b),
                _ => None,
            },
        };
        if let Some(val) = const_bool {
            self.diagnostics.push(
                Diagnostic::warning_with_code(
                    DiagnosticCode::CONSTANT_CONDITION,
                    Some("constant-condition"),
                    expr.span,
                    format!("condition is always `{val}`"),
                )
                .with_detail_info(DiagnosticDetail::ConstantCondition { value: val })
                .with_help(format!(
                    "simplify this branch since the condition always evaluates to `{val}`"
                )),
            );
            return;
        }
        // Flag `x == x` / `x != x` on identical local variables (excluding floats where NaN != NaN).
        if let ExprKind::Binary { op, left, right } = &expr.kind
            && matches!(op, BinaryOp::Eq | BinaryOp::Ne)
            && !matches!(
                self.sema.get_type(*left),
                Type::Primitive(
                    crate::ast::PrimitiveKind::Float | crate::ast::PrimitiveKind::Double
                )
            )
            && let (
                Some(Resolution::Local { decl_span: a, .. }),
                Some(Resolution::Local { decl_span: b, .. }),
            ) = (
                self.sema.get_resolution(strip_parens(self.arena, *left)),
                self.sema.get_resolution(strip_parens(self.arena, *right)),
            )
            && a == b
        {
            let val = *op == BinaryOp::Eq;
            self.diagnostics.push(
                Diagnostic::warning_with_code(
                    DiagnosticCode::CONSTANT_CONDITION,
                    Some("constant-condition"),
                    expr.span,
                    format!("condition is always `{val}` (comparing a variable to itself)"),
                )
                .with_detail_info(DiagnosticDetail::ConstantCondition { value: val })
                .with_help(
                    "check whether one side of the comparison was meant to be a different variable",
                ),
            );
        }
    }

    fn extract_null_refinements(&self, cond: ExprId) -> NullRefinementPair {
        let expr = self.arena.expr(strip_parens(self.arena, cond));
        match &expr.kind {
            ExprKind::Unary {
                op: UnaryOp::LogNot,
                expr: inner,
            } => {
                let (t, f) = self.extract_null_refinements(*inner);
                (f, t)
            }
            ExprKind::Binary { op, left, right } if matches!(op, BinaryOp::Eq | BinaryOp::Ne) => {
                let l = strip_parens(self.arena, *left);
                let r = strip_parens(self.arena, *right);
                let local_span =
                    if matches!(self.arena.expr(r).kind, ExprKind::Literal(Literal::Null)) {
                        match self.sema.get_resolution(l) {
                            Some(Resolution::Local { decl_span, .. }) => Some(*decl_span),
                            _ => None,
                        }
                    } else if matches!(self.arena.expr(l).kind, ExprKind::Literal(Literal::Null)) {
                        match self.sema.get_resolution(r) {
                            Some(Resolution::Local { decl_span, .. }) => Some(*decl_span),
                            _ => None,
                        }
                    } else {
                        None
                    };
                if let Some(span) = local_span {
                    if *op == BinaryOp::Eq {
                        return (
                            Some((span, NullState::AlwaysNull)),
                            Some((span, NullState::NonNull)),
                        );
                    }
                    return (
                        Some((span, NullState::NonNull)),
                        Some((span, NullState::AlwaysNull)),
                    );
                }
                (None, None)
            }
            ExprKind::InstanceOf(io) => {
                if let Some(Resolution::Local { decl_span, .. }) =
                    self.sema.get_resolution(strip_parens(self.arena, io.expr))
                {
                    return (Some((*decl_span, NullState::NonNull)), None);
                }
                (None, None)
            }
            _ => (None, None),
        }
    }

    fn finish(self) {
        let unused_suppressed = is_suppressed(&self.suppressed, &["unused"]);
        let leak_suppressed = is_suppressed(&self.suppressed, &["resource", "resource-leak"]);

        let mut locals: Vec<LocalMeta> = self.locals.into_values().collect();
        locals.sort_by_key(|m| m.decl_span.range.start);

        for meta in locals {
            if self.cfg.unused
                && !unused_suppressed
                && !meta.is_param_or_catch
                && meta.read_count == 0
                && !meta.is_resource
            {
                let name = meta.name.as_str();
                let mut diag = Diagnostic::warning_with_code(
                    DiagnosticCode::UNUSED_LOCAL,
                    Some("unused"),
                    meta.decl_span,
                    format!("local variable `{name}` is never used"),
                )
                .with_detail_info(DiagnosticDetail::UnusedSymbol {
                    kind: UnusedKind::LocalVariable,
                    name: name.to_string(),
                })
                .with_help(format!("remove unused local variable `{name}`"));
                if meta.side_effect_free_init
                    && !meta.has_assignment
                    && let Some(stmt_span) = meta.stmt_span
                {
                    let remove_span = expand_line_removal_span(self.file, stmt_span);
                    diag = diag.with_suggestion(Suggestion::new(
                        remove_span,
                        "",
                        format!("remove unused local variable `{name}`"),
                        Applicability::MachineApplicable,
                    ));
                }
                self.diagnostics.push(diag);
            }
            if self.cfg.resource_leak
                && !leak_suppressed
                && meta.is_resource
                && !meta.resource_handled
            {
                let name = meta.name.as_str();
                let res_ty = meta
                    .resource_type
                    .clone()
                    .unwrap_or_else(|| "AutoCloseable".to_string());
                let mut diag = Diagnostic::warning_with_code(
                    DiagnosticCode::RESOURCE_LEAK,
                    Some("resource-leak"),
                    meta.decl_span,
                    format!("potential resource leak: `{name}` (`{res_ty}`) is never closed"),
                )
                .with_detail_info(DiagnosticDetail::ResourceLeak {
                    var_name: name.to_string(),
                    resource_type: res_ty.clone(),
                })
                .with_help(format!(
                    "manage `{name}` with a try-with-resources statement (`try (var {name} = ...) {{ ... }}`) or call `{name}.close()`"
                ));
                if let Some(stmt_span) = meta.stmt_span
                    && !stmt_span.file.is_synthetic()
                {
                    diag = diag.with_label(Label::secondary(
                        stmt_span,
                        format!("`{res_ty}` opened here outside a try-with-resources block"),
                    ));
                }
                self.diagnostics.push(diag);
            }
        }
    }
}

fn strip_parens(arena: &AstArena, mut expr_id: ExprId) -> ExprId {
    while let ExprKind::Paren(inner) = arena.expr(expr_id).kind {
        expr_id = inner;
    }
    expr_id
}

fn is_side_effect_free_expr(arena: &AstArena, expr_id: ExprId) -> bool {
    match &arena.expr(strip_parens(arena, expr_id)).kind {
        ExprKind::Literal(_) | ExprKind::Ident(_) | ExprKind::This(_) | ExprKind::Super(_) => true,
        ExprKind::FieldAccess { receiver, .. } => is_side_effect_free_expr(arena, *receiver),
        _ => false,
    }
}

fn stmt_obviously_diverges(arena: &AstArena, stmt_id: StmtId) -> bool {
    match arena.stmt(stmt_id) {
        Stmt::Return { .. } | Stmt::Throw { .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {
            true
        }
        Stmt::Block(b) => arena
            .stmt_list(b.stmts)
            .last()
            .is_some_and(|&last| stmt_obviously_diverges(arena, last)),
        _ => false,
    }
}
