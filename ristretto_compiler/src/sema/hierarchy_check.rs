//! Phase 3 of semantic analysis: inheritance rules, sealed classes, records, overrides,
//! abstract method implementation checking, and synthetic bridge method computation.

use crate::ast::{ModifierFlags, PrimitiveKind};
use crate::diagnostic::{
    Applicability, Diagnostic, DiagnosticBag, DiagnosticCode, Label, Suggestion,
};
use crate::intern::Symbol;
use crate::sema::env::{
    BridgeMethod, ClassKind, ClassSymbol, METHOD_TYPE_VAR_TAG, MethodSymbol, SymbolTable,
    TypeParamSymbol,
};
use crate::span::TextRange;
use crate::types::hierarchy::{
    build_type_param_subst, is_erased_subtype, is_subtype, is_subtype_unchecked,
};
use crate::types::{ClassType, Type, TypeArg, TypeVar, method_descriptor};
use ahash::{AHashMap, AHashSet};
use smallvec::SmallVec;
use std::sync::Arc;

pub(crate) type HierarchyCheckResult = (Option<(Symbol, Vec<BridgeMethod>)>, DiagnosticBag);

/// Run Phase 3 hierarchy/override checks for a single source-declared class against `table`.
pub(crate) fn check_class_hierarchy(
    cls: &ClassSymbol,
    table: &SymbolTable,
) -> HierarchyCheckResult {
    let mut bag = DiagnosticBag::new();

    check_class_modifiers(cls, &mut bag);
    check_supertypes(cls, table, &mut bag);
    check_sealed_rules(cls, table, &mut bag);
    check_duplicate_methods(cls, &mut bag);
    check_type_parameter_bounds(&cls.type_params, cls.package, table, &mut bag);
    for method in &cls.methods {
        check_type_parameter_bounds(&method.type_params, cls.package, table, &mut bag);
        for thrown in &method.throws {
            if !thrown.is_error() && !is_subtype(table, thrown, &Type::throwable()) {
                bag.push(
                    Diagnostic::error(
                        DiagnosticCode::EXCEPTION,
                        method.span,
                        format!("{thrown} cannot be converted to Throwable"),
                    )
                    .with_help(
                        "only subclasses of `java.lang.Throwable` may appear in a `throws` clause",
                    ),
                );
            }
        }
    }

    if cls.has_functional_interface_annotation {
        let ty = crate::sema::env::default_class_type(cls);
        if table.resolve_functional_interface(&ty).is_none() {
            bag.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    format!(
                        "Unexpected @FunctionalInterface annotation: {} is not a functional interface",
                        cls.simple_name
                    ),
                )
                .with_help(
                    "a `@FunctionalInterface` must be an interface with exactly one abstract method; adjust its abstract methods or remove `@FunctionalInterface`",
                ),
            );
        }
    }

    // For anonymous diamonds the actual supertype is only known after inference.
    if cls.is_diamond_anon {
        return (None, bag);
    }
    let bridges = check_overrides_and_abstracts(cls, table, &mut bag);
    let bridge_entry = if bridges.is_empty() {
        None
    } else {
        Some((cls.internal_name, bridges))
    };
    (bridge_entry, bag)
}

// Validate resolved declarations once, after all hierarchy headers are available.
pub(super) fn check_type_parameter_bounds(
    params: &[TypeParamSymbol],
    package: Symbol,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    if params.is_empty() {
        return;
    }
    let mut declared = AHashMap::new();
    for param in params {
        if declared.insert(param.name, param).is_some() {
            diagnostics.push(Diagnostic::error(
                DiagnosticCode::DUPLICATE,
                param.span,
                format!("type variable {} is already defined", param.name),
            ));
        }
        let before = diagnostics.items().len();
        if let Some(first) = param.bounds.first()
            && !first.is_error()
            && !matches!(first, Type::Class(_) | Type::TypeVar(_))
        {
            diagnostics.push(Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                param.span,
                format!("unexpected type: invalid type bound {first}"),
            ));
        }
        if param.bounds.len() > 1 && matches!(param.bounds.first(), Some(Type::TypeVar(_))) {
            diagnostics.push(Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                param.span,
                "a type variable may not be followed by other bounds",
            ));
        }
        for (i, bound) in param.bounds.iter().enumerate().skip(1) {
            if !bound.is_error()
                && !matches!(bound, Type::Class(ct)
                if table.get_class_sym(ct.internal_name).is_some_and(|c| c.is_interface()))
            {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    param.span,
                    format!("interface expected here, found {bound}"),
                ));
            } else if !bound.is_error()
                && param
                    .bounds
                    .iter()
                    .take(i)
                    .any(|b| b.internal_symbol() == bound.internal_symbol())
            {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    param.span,
                    format!("repeated interface {bound}"),
                ));
            }
        }
        if param.bounds.len() > 1
            && diagnostics.items().len() == before
            && param.bounds.iter().all(|b| matches!(b, Type::Class(_)))
        {
            check_intersection(param, package, table, diagnostics);
        }
    }
    // Only direct variable bounds form cycles. Comparable<T> is a valid F-bound.
    let mut done = AHashSet::new();
    for start in params {
        if done.contains(&start.name) || !matches!(start.bounds.first(), Some(Type::TypeVar(_))) {
            continue;
        }
        let mut path = AHashSet::new();
        let mut current = start;
        while let Some(Type::TypeVar(next)) = current.bounds.first() {
            if done.contains(&current.name) {
                break;
            }
            if !path.insert(current.name) {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::CYCLE,
                    current.span,
                    format!("cyclic inheritance involving {}", current.name),
                ));
                break;
            }
            let Some(&param) = declared.get(&next.name) else {
                break;
            };
            current = param;
        }
        done.extend(path);
    }
}

// JLS 4.9 defines the members of an intersection via a notional declaration
// in the package of the bound. Reuse the normal inheritance checks, including
// generic substitution, default conflicts and return-type substitutability.
fn check_intersection(
    param: &TypeParamSymbol,
    package: Symbol,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    let Some((first, rest)) = param.bounds.split_first() else {
        return;
    };
    let interface = table
        .get_class_sym(first.internal_symbol())
        .is_some_and(|c| c.is_interface());
    let intersection = ClassSymbol {
        internal_name: Symbol::EMPTY,
        simple_name: param.name,
        package,
        enclosing_class: None,
        nest_host: Symbol::EMPTY,
        kind: if interface {
            ClassKind::Interface
        } else {
            ClassKind::Class
        },
        access_flags: 0x0400,
        source_modifiers: ModifierFlags::ABSTRACT,
        is_source: true,
        file_id: param.span.file,
        span: param.span,
        name_span: param.span,
        type_params: Vec::new(),
        super_class: (!interface).then(|| first.clone()),
        interfaces: if interface {
            param.bounds.clone()
        } else {
            rest.to_vec()
        },
        permitted_subclasses: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        record_components: Vec::new(),
        nested_classes: AHashMap::new(),
        enum_constants: Vec::new(),
        enum_has_bodyless_constant: false,
        is_compact_source: false,
        is_in_static_context: false,
        is_diamond_anon: false,
        deprecated: false,
        has_functional_interface_annotation: false,
        documented: false,
        inherited: false,
        retention: None,
        annotation_targets: None,
        repeatable_container: None,
        module_name: None,
        method_index: AHashMap::new(),
        field_index: AHashMap::new(),
        members_indexed: false,
    };
    check_overrides_and_abstracts(&intersection, table, diagnostics);
}

/// Run Phase 3 checks across all source-declared classes (in parallel on native targets)
/// and populate `table.bridge_methods`.
pub fn check_hierarchies(table: &mut SymbolTable, diagnostics: &mut DiagnosticBag) {
    let check_one =
        |cls: &Arc<ClassSymbol>| -> HierarchyCheckResult { check_class_hierarchy(cls, table) };

    #[cfg(not(target_family = "wasm"))]
    let results: Vec<HierarchyCheckResult> = {
        use rayon::prelude::*;
        if table.class_arena.len() >= 16 {
            crate::driver::run_parallel(|| table.class_arena.par_iter().map(check_one).collect())
        } else {
            table.class_arena.iter().map(check_one).collect()
        }
    };

    #[cfg(target_family = "wasm")]
    let results: Vec<HierarchyCheckResult> = table.class_arena.iter().map(check_one).collect();

    let mut all_bridges: AHashMap<Symbol, Vec<BridgeMethod>> = AHashMap::new();
    for (bridge_opt, bag) in results {
        if let Some((name, bridges)) = bridge_opt {
            all_bridges.insert(name, bridges);
        }
        diagnostics.extend(bag.into_vec());
    }

    table.bridge_methods = all_bridges;
}

fn is_local_class(cls: &ClassSymbol) -> bool {
    !cls.simple_name.is_empty()
        && cls
            .internal_name
            .as_str()
            .rsplit_once('$')
            .is_some_and(|(_, tail)| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

fn class_type_has_direct_wildcard(ct: &ClassType) -> bool {
    ct.args
        .iter()
        .any(|a| matches!(a, TypeArg::Wildcard { .. }))
        || ct
            .owner
            .as_deref()
            .is_some_and(class_type_has_direct_wildcard)
}

#[expect(
    clippy::too_many_lines,
    reason = "Enforces JLS class/interface/enum/record/annotation/local modifier legality rules"
)]
fn check_class_modifiers(cls: &ClassSymbol, diagnostics: &mut DiagnosticBag) {
    let m = cls.source_modifiers;
    let is_local = is_local_class(cls);
    let mut allowed = match cls.kind {
        ClassKind::Class => {
            if is_local {
                ModifierFlags::ABSTRACT.0 | ModifierFlags::FINAL.0 | ModifierFlags::STRICTFP.0
            } else {
                ModifierFlags::PUBLIC.0
                    | ModifierFlags::ABSTRACT.0
                    | ModifierFlags::FINAL.0
                    | ModifierFlags::STRICTFP.0
                    | ModifierFlags::SEALED.0
                    | ModifierFlags::NON_SEALED.0
            }
        }
        ClassKind::Interface => {
            if is_local {
                ModifierFlags::ABSTRACT.0 | ModifierFlags::STRICTFP.0
            } else {
                ModifierFlags::PUBLIC.0
                    | ModifierFlags::ABSTRACT.0
                    | ModifierFlags::STRICTFP.0
                    | ModifierFlags::SEALED.0
                    | ModifierFlags::NON_SEALED.0
            }
        }
        ClassKind::Annotation => {
            if is_local {
                ModifierFlags::ABSTRACT.0 | ModifierFlags::STRICTFP.0
            } else {
                ModifierFlags::PUBLIC.0 | ModifierFlags::ABSTRACT.0 | ModifierFlags::STRICTFP.0
            }
        }
        ClassKind::Enum => {
            if is_local {
                ModifierFlags::STRICTFP.0
            } else {
                ModifierFlags::PUBLIC.0 | ModifierFlags::STRICTFP.0
            }
        }
        ClassKind::Record => {
            if is_local {
                ModifierFlags::FINAL.0 | ModifierFlags::STRICTFP.0
            } else {
                ModifierFlags::PUBLIC.0 | ModifierFlags::FINAL.0 | ModifierFlags::STRICTFP.0
            }
        }
    };
    if cls.enclosing_class.is_some() && !is_local && !cls.simple_name.is_empty() {
        allowed |= ModifierFlags::STATIC.0 | ModifierFlags::PROTECTED.0 | ModifierFlags::PRIVATE.0;
    }
    if m.0 & !allowed != 0 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "modifier not allowed on this type declaration",
            )
            .with_help(
                "remove modifiers that are not permitted for this type or its nesting level",
            ),
        );
    }
    let access_mask =
        ModifierFlags::PUBLIC.0 | ModifierFlags::PROTECTED.0 | ModifierFlags::PRIVATE.0;
    if (m.0 & access_mask).count_ones() > 1 {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "illegal combination of access modifiers",
            )
            .with_help("specify at most one of `public`, `protected`, or `private`"),
        );
    }
    if m.contains(ModifierFlags::FINAL)
        && m.contains(ModifierFlags::ABSTRACT)
        && !cls.is_interface()
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "illegal combination of modifiers: abstract and final",
            )
            .with_help(
                "remove either `abstract` or `final`; an abstract class must be subclassable",
            ),
        );
    }
    if m.contains(ModifierFlags::SEALED) && m.contains(ModifierFlags::FINAL) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "illegal combination of modifiers: sealed and final",
            )
            .with_help("remove either `sealed` or `final`; use `final` to forbid all subclasses or `sealed` with `permits`"),
        );
    }
    if m.contains(ModifierFlags::SEALED) && m.contains(ModifierFlags::NON_SEALED) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "illegal combination of modifiers: sealed and non-sealed",
            )
            .with_help("choose either `sealed` (restricting subtypes) or `non-sealed` (re-opening the hierarchy)"),
        );
    }
    if m.contains(ModifierFlags::FINAL) && m.contains(ModifierFlags::NON_SEALED) {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::MODIFIER,
                cls.name_span,
                "illegal combination of modifiers: final and non-sealed",
            )
            .with_help("choose either `final` (no further subclasses) or `non-sealed` (open to subclassing)"),
        );
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Validates class superclass and interface hierarchy rules with contextual diagnostics"
)]
pub(super) fn check_supertypes(
    cls: &ClassSymbol,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    for parent in cls.super_class.iter().chain(&cls.interfaces) {
        if matches!(parent, Type::TypeVar(_))
            || matches!(parent, Type::Class(ct) if class_type_has_direct_wildcard(ct))
        {
            diagnostics.push(Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!("unexpected type: invalid direct supertype {parent}"),
            ));
        }
    }
    // Superclass checks for ordinary classes.
    if cls.kind == ClassKind::Class
        && let Some(sc) = &cls.super_class
        && !sc.is_error()
    {
        let sc_name = sc.internal_symbol();
        if is_erased_subtype(table, sc_name, Symbol::THROWABLE)
            && std::iter::successors(table.get_class_sym(cls.internal_name), |c| {
                table.get_class_sym(c.enclosing_class.filter(|_| c.needs_outer_this())?)
            })
            .any(|c| !c.type_params.is_empty())
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    "a generic class may not extend java.lang.Throwable",
                )
                .with_help("remove type parameters from this exception class or make it a `static` nested class"),
            );
        }
        if sc_name == Symbol::RECORD {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    "classes cannot directly extend java.lang.Record",
                )
                .with_help("declare a `record` instead of extending `java.lang.Record`"),
            );
        }
        if let Some(parent) = table.get_class_sym(sc_name) {
            if parent.is_interface() {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::HIERARCHY,
                        cls.name_span,
                        format!("no interface expected here: {}", parent.simple_name),
                    )
                    .with_help(format!(
                        "use `implements {}` instead of `extends {}`",
                        parent.simple_name, parent.simple_name
                    )),
                );
            }
            let is_enum_constant_body = parent.kind == ClassKind::Enum
                && cls.simple_name.is_empty()
                && cls.enclosing_class == Some(sc_name);
            if parent.is_final() && !is_enum_constant_body {
                let help = match parent.kind {
                    ClassKind::Enum => {
                        "`enum` types are implicitly `final` and cannot be subclassed".to_string()
                    }
                    ClassKind::Record => {
                        "`record` classes are implicitly `final` and cannot be subclassed"
                            .to_string()
                    }
                    _ => format!(
                        "remove `final` from `{}` or use composition instead of inheritance",
                        parent.simple_name
                    ),
                };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    format!("cannot inherit from final {}", parent.simple_name),
                )
                .with_help(help);
                if !parent.name_span.file.is_synthetic() {
                    let lbl = match parent.kind {
                        ClassKind::Enum => format!("enum `{}` declared here", parent.simple_name),
                        ClassKind::Record => {
                            format!("record `{}` declared here", parent.simple_name)
                        }
                        _ => format!("`{}` declared `final` here", parent.simple_name),
                    };
                    diag = diag.with_label(Label::secondary(parent.name_span, lbl));
                }
                diagnostics.push(diag);
            }
            if (parent.kind == ClassKind::Enum || sc_name.as_str() == "java/lang/Enum")
                && cls.kind != ClassKind::Enum
                && !is_enum_constant_body
            {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::HIERARCHY,
                        cls.name_span,
                        "classes cannot directly extend java.lang.Enum or an enum type",
                    )
                    .with_help("declare an `enum` instead of extending `java.lang.Enum`"),
                );
            }
        }
    }

    // Superinterface checks.
    let mut seen_ifaces = AHashSet::new();
    for iface in &cls.interfaces {
        if iface.is_error() {
            continue;
        }
        let iname = iface.internal_symbol();
        if !seen_ifaces.insert(iname) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DUPLICATE,
                    cls.name_span,
                    format!("repeated interface {}", iname.replace('/', ".")),
                )
                .with_help(format!(
                    "remove the duplicate `{}` from the interface list",
                    iname.replace('/', ".")
                )),
            );
        }
        if let Some(parent) = table.get_class_sym(iname)
            && !parent.is_interface()
        {
            let help = if cls.is_interface() {
                format!(
                    "an interface can only extend other interfaces; `{}` is a class",
                    parent.simple_name
                )
            } else {
                format!(
                    "`{}` is a class, not an interface; use `extends {}` instead of `implements`",
                    parent.simple_name, parent.simple_name
                )
            };
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    format!("interface expected here: {}", parent.simple_name),
                )
                .with_help(help),
            );
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Validates JLS §8.1.1.2 / §8.1.6 / §9.1.1.4 / §9.1.4 sealed, non-sealed, and permits hierarchy constraints"
)]
pub(super) fn check_sealed_rules(
    cls: &ClassSymbol,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    // 1. If a direct supertype is sealed, this class must be permitted AND declare final, sealed, or non-sealed.
    let mut direct_parents = Vec::new();
    if let Some(sc) = &cls.super_class {
        direct_parents.push(sc.internal_symbol());
    }
    for iface in &cls.interfaces {
        direct_parents.push(iface.internal_symbol());
    }

    let is_local_or_anon = cls.simple_name.is_empty() || is_local_class(cls);
    let mut has_sealed_direct_super = false;
    for pname in direct_parents {
        let Some(parent) = table.get_class_sym(pname) else {
            continue;
        };
        let parent_is_sealed = parent.source_modifiers.contains(ModifierFlags::SEALED)
            || !parent.permitted_subclasses.is_empty();
        if !parent_is_sealed {
            continue;
        }
        has_sealed_direct_super = true;
        // JLS §8.1.4 / §14.3 / §15.9.5: local and anonymous classes may not extend/implement a sealed type.
        if is_local_or_anon {
            let kind_str = if cls.simple_name.is_empty() {
                "anonymous classes"
            } else {
                "local classes"
            };
            let mut diag = Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!(
                    "{kind_str} must not extend sealed {}",
                    if parent.is_interface() {
                        "interface"
                    } else {
                        "class"
                    }
                ),
            )
            .with_help(format!(
                "declare a named top-level or member subtype permitted by `{}` instead",
                parent.simple_name
            ));
            if !parent.name_span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    parent.name_span,
                    format!("sealed type `{}` declared here", parent.simple_name),
                ));
            }
            diagnostics.push(diag);
            continue;
        }
        if !parent.permitted_subclasses.is_empty()
            && !parent
                .permitted_subclasses
                .iter()
                .any(|p| p == &cls.internal_name)
        {
            let mut diag = Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!(
                    "class {} is not allowed to extend sealed class: {}",
                    cls.simple_name, parent.simple_name
                ),
            )
            .with_help(format!(
                "add `{}` to the `permits` clause of `{}`",
                cls.simple_name, parent.simple_name
            ));
            if !parent.name_span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    parent.name_span,
                    format!("sealed type `{}` declared here", parent.simple_name),
                ));
            }
            diagnostics.push(diag);
        }
        let valid_modifier = cls.is_final()
            || cls.kind == ClassKind::Record
            || cls.kind == ClassKind::Enum
            || cls.source_modifiers.contains(ModifierFlags::SEALED)
            || cls.source_modifiers.contains(ModifierFlags::NON_SEALED);
        if !valid_modifier {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    format!(
                        "sealed, non-sealed or final modifiers expected on subtype {} of sealed type {}",
                        cls.simple_name, parent.simple_name
                    ),
                )
                .with_help(format!(
                    "add `final`, `sealed`, or `non-sealed` to `{}`",
                    cls.simple_name
                )),
            );
        }
    }

    let is_sealed = cls.source_modifiers.contains(ModifierFlags::SEALED);
    let illegal_sealed_combo = is_sealed
        && (cls.source_modifiers.contains(ModifierFlags::FINAL)
            || cls.source_modifiers.contains(ModifierFlags::NON_SEALED));
    let has_error_parent = cls.super_class.as_ref().is_some_and(Type::is_error)
        || cls.interfaces.iter().any(Type::is_error);
    // JLS §8.1.1.2 / §9.1.1.4: `non-sealed` requires a `sealed` direct supertype.
    if cls.source_modifiers.contains(ModifierFlags::NON_SEALED)
        && !illegal_sealed_combo
        && !has_sealed_direct_super
        && !has_error_parent
    {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!(
                    "modifier non-sealed not allowed here: {} does not have any sealed supertypes",
                    cls.simple_name
                ),
            )
            .with_help("remove `non-sealed` or extend/implement a `sealed` supertype"),
        );
    }

    // JLS §8.1.6 / §9.1.4: `permits` is only valid on a `sealed` class or interface.
    if !is_sealed && !cls.permitted_subclasses.is_empty() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!(
                    "invalid permits clause: {} must be declared sealed",
                    cls.simple_name
                ),
            )
            .with_help(format!(
                "add `sealed` to `{}` or remove the `permits` clause",
                cls.simple_name
            )),
        );
    }
    // JLS §8.1.1.2 / §9.1.1.4: a `sealed` type must have at least one permitted direct subtype.
    if is_sealed && !illegal_sealed_combo && cls.permitted_subclasses.is_empty() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::HIERARCHY,
                cls.name_span,
                format!(
                    "sealed {} must have subclasses",
                    if cls.is_interface() {
                        "interface"
                    } else {
                        "class"
                    }
                ),
            )
            .with_help(
                "declare at least one direct subtype in the same compilation unit or list subtypes in a `permits` clause",
            ),
        );
    }

    // 2. If this class is sealed with explicit `permits`, verify no duplicates, direct extension,
    //    and same-module (named module) / same-package (unnamed module) membership (JLS §8.1.6).
    let cls_mod = table
        .file_modules
        .get(&cls.file_id)
        .map(String::as_str)
        .or(cls.module_name.as_deref());
    let mut seen_permits: AHashSet<&str> = AHashSet::new();
    for perm in &cls.permitted_subclasses {
        if !seen_permits.insert(perm.as_str()) {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::DUPLICATE,
                    cls.name_span,
                    format!(
                        "invalid permits clause: repeated permitted subtype {}",
                        perm.replace(['/', '$'], ".")
                    ),
                )
                .with_help("remove the duplicate type from the `permits` clause"),
            );
            continue;
        }
        if let Some(sub) = table.get_class(perm) {
            let directly_extends = sub
                .super_class
                .as_ref()
                .is_some_and(|s| s.internal_symbol() == cls.internal_name)
                || sub
                    .interfaces
                    .iter()
                    .any(|i| i.internal_symbol() == cls.internal_name);
            if !directly_extends {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    cls.name_span,
                    format!(
                        "invalid permits clause: {} must directly extend {}",
                        sub.simple_name, cls.simple_name
                    ),
                )
                .with_help(format!(
                    "have `{}` directly extend/implement `{}`, or remove it from `permits`",
                    sub.simple_name, cls.simple_name
                ));
                if !sub.name_span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sub.name_span,
                        format!("`{}` declared here", sub.simple_name),
                    ));
                }
                diagnostics.push(diag);
            }
            let sub_mod = table
                .file_modules
                .get(&sub.file_id)
                .map(String::as_str)
                .or(sub.module_name.as_deref());
            let scope_ok = match (cls_mod, sub_mod) {
                (Some(cm), Some(sm)) => cm == sm,
                (None, None) => cls.package == sub.package,
                _ => false,
            };
            if !scope_ok {
                let msg = if cls_mod.is_some() {
                    format!(
                        "invalid permits clause: {} must be in the same module as {}",
                        sub.simple_name, cls.simple_name
                    )
                } else {
                    format!(
                        "invalid permits clause: {} must be in the same package as {}",
                        sub.simple_name, cls.simple_name
                    )
                };
                diagnostics.push(
                    Diagnostic::error(DiagnosticCode::HIERARCHY, cls.name_span, msg).with_help(
                        "move the permitted subtype into the same package (or same named module) as the sealed supertype",
                    ),
                );
            }
        }
    }
}

fn check_duplicate_methods(cls: &ClassSymbol, diagnostics: &mut DiagnosticBag) {
    let mut seen: AHashMap<(Symbol, Vec<String>), crate::span::Span> = AHashMap::new();
    for m in &cls.methods {
        if m.is_bridge_or_synthetic() || m.params.iter().any(Type::contains_error) {
            continue;
        }
        let erased_params: Vec<String> =
            m.params.iter().map(|p| p.erasure().descriptor()).collect();
        if let Some(prev_span) = seen.insert((m.name, erased_params), m.span) {
            let mut diag = Diagnostic::error(
                DiagnosticCode::DUPLICATE,
                m.span,
                format!(
                    "method {} is already defined in class {}",
                    m.name, cls.simple_name
                ),
            )
            .with_help(
                "change the method name or parameter types, or remove the duplicate declaration",
            );
            if !prev_span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    prev_span,
                    format!("previous definition of `{}` here", m.name),
                ));
            }
            diagnostics.push(diag);
        }
    }
}

// JLS §4.5.1 type equality treating `?` and `? extends java.lang.Object` as identical.
fn same_type_jls(a: &Type, b: &Type) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Type::Class(ca), Type::Class(cb)) => same_class_type_jls(ca, cb),
        (Type::Array(ea), Type::Array(eb)) => same_type_jls(ea, eb),
        (Type::Intersection(ba), Type::Intersection(bb)) => {
            ba.len() == bb.len() && ba.iter().zip(bb.iter()).all(|(x, y)| same_type_jls(x, y))
        }
        _ => false,
    }
}

fn same_class_type_jls(a: &ClassType, b: &ClassType) -> bool {
    if a.internal_name != b.internal_name || a.args.len() != b.args.len() {
        return false;
    }
    if !a
        .args
        .iter()
        .zip(b.args.iter())
        .all(|(x, y)| same_type_arg_jls(x, y))
    {
        return false;
    }
    match (&a.owner, &b.owner) {
        (None, None) => true,
        (Some(oa), Some(ob)) => same_class_type_jls(oa, ob),
        _ => false,
    }
}

fn same_type_arg_jls(a: &TypeArg, b: &TypeArg) -> bool {
    match (a, b) {
        (TypeArg::Exact(ta), TypeArg::Exact(tb)) => same_type_jls(ta, tb),
        (
            TypeArg::Wildcard {
                upper: ua,
                lower: la,
            },
            TypeArg::Wildcard {
                upper: ub,
                lower: lb,
            },
        ) => {
            fn norm_upper(u: Option<&Arc<Type>>) -> Option<&Type> {
                match u.map(Arc::as_ref) {
                    Some(Type::Class(ct))
                        if ct.internal_name == Symbol::OBJECT
                            && ct.args.is_empty()
                            && ct.owner.is_none() =>
                    {
                        None
                    }
                    other => other,
                }
            }
            let u_eq = match (norm_upper(ua.as_ref()), norm_upper(ub.as_ref())) {
                (None, None) => true,
                (Some(x), Some(y)) => same_type_jls(x, y),
                _ => false,
            };
            let l_eq = match (la.as_deref(), lb.as_deref()) {
                (None, None) => true,
                (Some(x), Some(y)) => same_type_jls(x, y),
                _ => false,
            };
            u_eq && l_eq
        }
        _ => false,
    }
}

fn variable_owner(method: &MethodSymbol) -> Symbol {
    if let Some(first) = method.type_params.first()
        && !first.span.file.is_synthetic()
    {
        super::enter::method_variable_owner(&method.owner, first.span)
    } else {
        method.owner
    }
}

/// Substitute only method-owned type variables (never clobbering class type variables that
/// happen to share the same simple name after supertype substitution).
fn subst_method_tvs(ty: &Type, map: &AHashMap<Symbol, Type>, method_owner: Symbol) -> Type {
    match ty {
        Type::TypeVar(tv)
            if (tv.owner == METHOD_TYPE_VAR_TAG
                || tv.owner == method_owner
                || tv.owner == Symbol::EMPTY)
                && let Some(rep) = map.get(&tv.name) =>
        {
            rep.clone()
        }
        Type::Class(c) => {
            if c.args.is_empty() && c.owner.is_none() {
                ty.clone()
            } else {
                Type::Class(ClassType {
                    internal_name: c.internal_name,
                    args: c
                        .args
                        .iter()
                        .map(|arg| match arg {
                            TypeArg::Exact(t) => {
                                TypeArg::Exact(subst_method_tvs(t, map, method_owner))
                            }
                            TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                                upper: upper
                                    .as_deref()
                                    .map(|u| Arc::new(subst_method_tvs(u, map, method_owner))),
                                lower: lower
                                    .as_deref()
                                    .map(|l| Arc::new(subst_method_tvs(l, map, method_owner))),
                            },
                        })
                        .collect(),
                    is_raw: c.is_raw,
                    owner: c.owner.as_deref().map(|o| {
                        let Type::Class(co) =
                            subst_method_tvs(&Type::Class(o.clone()), map, method_owner)
                        else {
                            return Arc::new(o.clone());
                        };
                        Arc::new(co)
                    }),
                })
            }
        }
        Type::Array(elem) => Type::Array(Arc::new(subst_method_tvs(elem, map, method_owner))),
        Type::Intersection(bounds) => Type::Intersection(
            bounds
                .iter()
                .map(|b| subst_method_tvs(b, map, method_owner))
                .collect(),
        ),
        _ => ty.clone(),
    }
}

fn build_method_tv_adaptation(
    m: &MethodSymbol,
    parent: &MethodSymbol,
) -> (AHashMap<Symbol, Type>, AHashMap<Symbol, Type>) {
    let m_tp_names: SmallVec<[Symbol; 4]> = m.type_params.iter().map(|tp| tp.name).collect();
    let m_owner = variable_owner(m);
    let vars: AHashMap<Symbol, Type> = m
        .type_params
        .iter()
        .map(|tp| {
            let bound = tp.upper_bound().tag_type_vars_scoped(
                &m_tp_names,
                Some(m_owner),
                METHOD_TYPE_VAR_TAG,
            );
            (
                tp.name,
                Type::TypeVar(TypeVar {
                    name: tp.name,
                    owner: METHOD_TYPE_VAR_TAG,
                    lower_bound: None,
                    upper_bound: Arc::new(bound),
                    capture_id: 0,
                }),
            )
        })
        .collect();
    let subst: AHashMap<Symbol, Type> = parent
        .type_params
        .iter()
        .zip(&m.type_params)
        .filter_map(|(p, q)| vars.get(&q.name).map(|ty| (p.name, ty.clone())))
        .collect();
    (vars, subst)
}

// JLS 8.4.2: either the same signature after adapting method variables,
// or a non-generic declaration equal to the inherited signature's erasure.
fn is_subsignature(
    m: &MethodSymbol,
    actual: &[Type],
    parent: &MethodSymbol,
    params: &[Type],
) -> bool {
    fn erased_form(ty: &Type) -> bool {
        match ty {
            Type::Class(c) => {
                c.args.is_empty() && c.owner.as_ref().is_none_or(|o| o.args.is_empty())
            }
            Type::Array(e) => erased_form(e),
            Type::TypeVar(_) => false,
            _ => true,
        }
    }
    if m.type_params.is_empty()
        && actual
            .iter()
            .zip(params)
            .all(|(a, b)| erased_form(a) && a.erasure() == b.erasure())
    {
        return true;
    }
    if m.type_params.len() != parent.type_params.len() {
        return false;
    }
    if m.type_params.is_empty() {
        return actual.len() == params.len()
            && actual.iter().zip(params).all(|(a, b)| same_type_jls(a, b));
    }
    let (vars, subst) = build_method_tv_adaptation(m, parent);
    let parent_owner = variable_owner(parent);
    let owner = variable_owner(m);
    parent.type_params.iter().zip(&m.type_params).all(|(p, q)| {
        same_type_jls(
            &subst_method_tvs(&p.upper_bound(), &subst, parent_owner),
            &subst_method_tvs(&q.upper_bound(), &vars, owner),
        )
    }) && params.iter().zip(actual).all(|(p, q)| {
        same_type_jls(
            &subst_method_tvs(p, &subst, parent_owner),
            &subst_method_tvs(q, &vars, owner),
        )
    })
}

/// Allocation-free erased JVM type leaf for fast parameter-signature comparison and hashing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ErasedLeaf {
    Primitive(PrimitiveKind),
    Void,
    Class(Symbol),
}

/// Allocation-free erased JVM parameter type (equivalent to `ty.erasure().descriptor()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ErasedParam {
    dims: u8,
    leaf: ErasedLeaf,
}

impl ErasedParam {
    #[inline]
    fn of(ty: &Type) -> Self {
        match ty {
            Type::Primitive(p) => Self {
                dims: 0,
                leaf: ErasedLeaf::Primitive(*p),
            },
            Type::Void => Self {
                dims: 0,
                leaf: ErasedLeaf::Void,
            },
            Type::Null | Type::Error => Self {
                dims: 0,
                leaf: ErasedLeaf::Class(Symbol::OBJECT),
            },
            Type::Class(c) => Self {
                dims: 0,
                leaf: ErasedLeaf::Class(c.internal_name),
            },
            Type::TypeVar(tv) => Self::of(&tv.upper_bound),
            Type::Intersection(bounds) => bounds.first().map_or(
                Self {
                    dims: 0,
                    leaf: ErasedLeaf::Class(Symbol::OBJECT),
                },
                Self::of,
            ),
            Type::Array(elem) => {
                let mut inner = Self::of(elem);
                inner.dims = inner.dims.saturating_add(1);
                inner
            }
        }
    }
}

type ErasedParams = SmallVec<[ErasedParam; 4]>;
type ErasedSig = (Symbol, ErasedParams);
type InheritedReturns<'a> = SmallVec<[(&'a MethodSymbol, &'a Type); 1]>;

#[inline]
fn erased_params_sig(params: &[Type]) -> ErasedParams {
    params.iter().map(ErasedParam::of).collect()
}

#[inline]
fn erased_params_eq(a: &[Type], b: &[Type]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(p, q)| ErasedParam::of(p) == ErasedParam::of(q))
}

struct SubstitutedMethod {
    method: MethodSymbol,
    params: Vec<Type>,
    return_type: Type,
}

struct InheritedMethod {
    owner_idx: u32,
    method_idx: u32,
    substituted: Option<Box<SubstitutedMethod>>,
    is_interface: bool,
}

impl InheritedMethod {
    #[inline]
    fn resolve<'a>(
        &'a self,
        owners: &'a [Arc<ClassSymbol>],
    ) -> Option<(&'a MethodSymbol, &'a [Type], &'a Type)> {
        if let Some(sub) = self.substituted.as_deref() {
            Some((&sub.method, &sub.params, &sub.return_type))
        } else {
            let m = owners
                .get(self.owner_idx as usize)?
                .methods
                .get(self.method_idx as usize)?;
            Some((m, &m.params, &m.return_type))
        }
    }
}

// The same erased signature can implement several inherited methods only
// when every bridge would forward to the same implementation.
fn register_bridge(
    targets: &mut AHashMap<(Symbol, Symbol), Symbol>,
    erased: Symbol,
    target: &MethodSymbol,
    span: crate::Span,
    diagnostics: &mut DiagnosticBag,
) -> bool {
    let key = (target.name, erased);
    if let Some(previous) = targets.get(&key) {
        if *previous != target.descriptor {
            diagnostics.push(Diagnostic::error(
                DiagnosticCode::OVERRIDE,
                span,
                format!(
                    "name clash: conflicting implementations of {} have the same erasure",
                    target.name
                ),
            ));
        }
        return false;
    }
    targets.insert(key, target.descriptor);
    true
}

/// Check method overrides against supertypes, verify abstract methods on concrete classes,
/// and return required JVM bridge methods.
#[expect(
    clippy::too_many_lines,
    reason = "JLS §8.4.8 override compatibility, abstract implementation, and bridge method synthesis"
)]
pub(super) fn check_overrides_and_abstracts(
    cls: &ClassSymbol,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) -> Vec<BridgeMethod> {
    // Collect all inherited non-private, non-static methods (substituted into `cls`'s type parameters).
    // Walk superclasses in BFS order BEFORE superinterfaces so closer concrete superclass overrides
    // (e.g., `PKIXCertPathValidatorResult.clone()`) always precede `java.lang.Object` methods.
    let mut owners: Vec<Arc<ClassSymbol>> = Vec::new();
    let must_implement_abstract = !cls.is_interface()
        && if cls.kind == ClassKind::Enum {
            cls.enum_constants.is_empty() || cls.enum_has_bodyless_constant
        } else {
            !cls.is_abstract()
        };
    let mut inherited: Vec<InheritedMethod> = Vec::new();
    let mut inherited_by_name: AHashMap<Symbol, SmallVec<[usize; 4]>> = AHashMap::new();
    let mut queue = std::collections::VecDeque::new();
    let mut iface_queue = std::collections::VecDeque::new();
    if let Some(Type::Class(sc)) = &cls.super_class {
        queue.push_back(sc.clone());
    }
    for iface in &cls.interfaces {
        if let Type::Class(ic) = iface {
            iface_queue.push_back(ic.clone());
        }
    }

    let mut visited: AHashMap<Symbol, ClassType> = AHashMap::new();
    while let Some(cur) = queue.pop_front().or_else(|| iface_queue.pop_front()) {
        if let Some(prev) = visited.get(&cur.internal_name) {
            if !same_class_type_jls(prev, &cur)
                && table
                    .with_class_sym(cur.internal_name, ClassSymbol::is_interface)
                    .unwrap_or(false)
            {
                let iface_dot = cur.internal_name.replace('/', ".");
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::HIERARCHY,
                        cls.name_span,
                        format!("{iface_dot} cannot be inherited with different arguments"),
                    )
                    .with_help(format!(
                        "unify the type arguments passed to `{iface_dot}` across all supertypes"
                    )),
                );
            }
            continue;
        }
        let cur_internal = cur.internal_name;
        let cur_is_raw = cur.is_raw;
        let cur_args_empty = cur.args.is_empty();
        let Some(pcls) = table.get_class_sym(cur_internal) else {
            visited.insert(cur_internal, cur);
            continue;
        };
        let raw = cur_is_raw || (cur_args_empty && !pcls.type_params.is_empty());
        let mut subst = build_type_param_subst(table, &cur);
        visited.insert(cur_internal, cur);

        let owner_idx = u32::try_from(owners.len()).unwrap_or(u32::MAX);
        owners.push(pcls);
        let Some(pcls_ref) = owners.last() else {
            continue;
        };
        let pcls_is_iface = pcls_ref.is_interface();
        for (m_idx, m) in pcls_ref.methods.iter().enumerate() {
            if m.is_constructor() || m.is_private() || m.is_bridge_or_synthetic() {
                continue;
            }
            // JLS §9.2: an interface implicitly declares only `public` members of `java.lang.Object`
            // (never `protected` methods like `Object.clone()` or `Object.finalize()`).
            if cls.is_interface() && cur_internal == Symbol::OBJECT && !m.is_public() {
                continue;
            }
            // JLS §9.4.1: static methods of interfaces are never inherited.
            if pcls_is_iface && m.is_static() {
                continue;
            }
            // JLS §8.4.8: package-private methods are only inherited within the same package.
            if !m.is_public() && !m.is_protected() && pcls_ref.package != cls.package {
                // An inaccessible abstract method still prevents instantiation.
                // Only a declaration in its own package can override it directly,
                // possibly widening visibility for subsequent subclasses.
                if must_implement_abstract && m.is_abstract() {
                    let overridden = owners.iter().take(owner_idx as usize).any(|nearer| {
                        nearer.package == pcls_ref.package && {
                            let nearer_ct =
                                crate::sema::env::default_class_type_with_owner(table, nearer);
                            let Some(proj) = crate::types::hierarchy::project_supertype(
                                table,
                                &nearer_ct,
                                pcls_ref.internal_name,
                            ) else {
                                return false;
                            };
                            let proj_params: Option<Vec<Type>> = (!proj.is_raw).then(|| {
                                let psubst = build_type_param_subst(table, &proj);
                                m.params.iter().map(|p| p.substitute(&psubst)).collect()
                            });
                            let expected = proj_params.as_deref().unwrap_or(&m.params);
                            nearer.methods.iter().any(|candidate| {
                                candidate.name == m.name
                                    && !candidate.is_private()
                                    && !candidate.is_static()
                                    && (erased_params_eq(&candidate.params, &m.params)
                                        || erased_params_eq(&candidate.params, expected))
                            })
                        }
                    });
                    if !overridden {
                        diagnostics.push(Diagnostic::error(
                            DiagnosticCode::OVERRIDE,
                            cls.name_span,
                            format!(
                                "{} does not override package-private abstract method {} in {}",
                                cls.simple_name, m.name, pcls_ref.internal_name
                            ),
                        ));
                    }
                }
                continue;
            }
            // JLS §4.8: static members of a raw type are not erased, and instance generic methods
            // on a raw supertype lose their method type parameters upon erasure.
            let raw_member = raw && !m.is_static();
            let needs_subst = raw_member
                || (!m.is_static()
                    && !subst.is_empty()
                    && (m.params.iter().any(Type::contains_type_var)
                        || m.return_type.contains_type_var()
                        || m.throws.iter().any(Type::contains_type_var)
                        || m.type_params
                            .iter()
                            .any(|tp| tp.bounds.iter().any(Type::contains_type_var))));
            let substituted = needs_subst.then(|| {
                // Tag this method's own type parameters with `METHOD_TYPE_VAR_TAG` before class
                // substitution so subclass class type variables of the same name are never clobbered
                // during `is_subsignature` alpha-renaming.
                let m_tp_names: SmallVec<[Symbol; 4]> =
                    m.type_params.iter().map(|tp| tp.name).collect();
                let hidden: SmallVec<[(Symbol, Type); 4]> =
                    if !m_tp_names.is_empty() && !subst.is_empty() {
                        m_tp_names
                            .iter()
                            .filter_map(|&name| subst.remove(&name).map(|ty| (name, ty)))
                            .collect()
                    } else {
                        SmallVec::new()
                    };
                let adapt = |t: &Type| {
                    if raw_member {
                        t.erasure()
                    } else if m_tp_names.is_empty() {
                        t.substitute(&subst)
                    } else {
                        t.tag_type_vars(&m_tp_names, METHOD_TYPE_VAR_TAG)
                            .substitute(&subst)
                    }
                };
                let sp: Vec<Type> = m.params.iter().map(&adapt).collect();
                let sr = adapt(&m.return_type);
                let mut inherited_method = m.clone();
                inherited_method.throws = m.throws.iter().map(&adapt).collect();
                if raw_member {
                    inherited_method.type_params.clear();
                } else {
                    for tp in &mut inherited_method.type_params {
                        // Adaptation already tagged the method variables. Do not rebind an
                        // enclosing method variable introduced by class substitution.
                        tp.span = crate::span::Span::SYNTHETIC;
                        for bound in &mut tp.bounds {
                            *bound = if m_tp_names.is_empty() {
                                bound.substitute(&subst)
                            } else {
                                bound
                                    .tag_type_vars(&m_tp_names, METHOD_TYPE_VAR_TAG)
                                    .substitute(&subst)
                            };
                        }
                    }
                }
                subst.extend(hidden);
                Box::new(SubstitutedMethod {
                    method: inherited_method,
                    params: sp,
                    return_type: sr,
                })
            });
            let idx = inherited.len();
            inherited.push(InheritedMethod {
                owner_idx,
                method_idx: u32::try_from(m_idx).unwrap_or(u32::MAX),
                substituted,
                is_interface: pcls_is_iface,
            });
            inherited_by_name.entry(m.name).or_default().push(idx);
        }
        if let Some(sc) = &pcls_ref.super_class {
            let inst = if raw {
                sc.erasure()
            } else if subst.is_empty() {
                sc.clone()
            } else {
                sc.substitute(&subst)
            };
            if let Type::Class(sc_ct) = inst {
                if pcls_is_iface {
                    iface_queue.push_back(sc_ct);
                } else {
                    queue.push_back(sc_ct);
                }
            }
        }
        for iface in &pcls_ref.interfaces {
            let inst = if raw {
                iface.erasure()
            } else if subst.is_empty() {
                iface.clone()
            } else {
                iface.substitute(&subst)
            };
            if let Type::Class(ic) = inst {
                iface_queue.push_back(ic);
            }
        }
    }

    let mut bridges = Vec::new();
    let mut bridge_targets = AHashMap::new();

    // A specialized generic declaration is a valid bridge target. A separate
    // superclass overload occupying the same JVM slot must retain its dispatch.
    let inherited_overload = |method: &MethodSymbol, params: &[Type]| {
        inherited_by_name.get(&method.name).is_some_and(|indices| {
            indices
                .iter()
                .filter_map(|&i| inherited.get(i))
                .filter(|item| !item.is_interface)
                .filter_map(|item| item.resolve(&owners))
                .any(|(other, adapted, _)| {
                    other.descriptor == method.descriptor && !erased_params_eq(adapted, params)
                })
        })
    };

    let has_error_supertype = cls.super_class.as_ref().is_some_and(Type::contains_error)
        || cls.interfaces.iter().any(Type::contains_error);

    // Check every declared method against inherited methods with same name & erased param count.
    for m in &cls.methods {
        if m.params.iter().any(Type::contains_error) {
            continue;
        }
        // JLS 15.9.5: non-private methods in an anonymous diamond have an implicit @Override.
        let implicit_override = cls.is_diamond_anon
            && !m.is_private()
            && !m.is_constructor()
            && !m.is_bridge_or_synthetic();
        if let Some(span) = m
            .override_span
            .or_else(|| implicit_override.then_some(m.span))
            && !has_error_supertype
        {
            let accessor = cls.kind == ClassKind::Record
                && m.params.is_empty()
                && cls
                    .record_components
                    .iter()
                    .any(|rc| rc.name == m.name.as_str());
            let matches = !m.is_static()
                && !m.is_private()
                && inherited_by_name.get(&m.name).is_some_and(|indices| {
                    indices.iter().any(|&idx| {
                        inherited
                            .get(idx)
                            .and_then(|item| item.resolve(&owners))
                            .is_some_and(|(parent, params, _)| {
                                !parent.is_static()
                                    && params.len() == m.params.len()
                                    && erased_params_eq(params, &m.params)
                            })
                    })
                });
            if !matches && !accessor {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::INVALID_OVERRIDE,
                    span,
                    "method does not override or implement a method from a supertype",
                )
                .with_help(
                    "check the method name and parameter types against supertypes, or remove `@Override`",
                );
                if let Some(ov_span) = m.override_span
                    && !ov_span.file.is_synthetic()
                {
                    diag = diag.with_suggestion(Suggestion::new(
                        ov_span,
                        "",
                        "remove `@Override`",
                        Applicability::MachineApplicable,
                    ));
                }
                diagnostics.push(diag);
            }
        }
        if m.is_constructor() || m.is_bridge_or_synthetic() {
            continue;
        }

        if cls.is_interface()
            && !m.is_abstract()
            && !m.is_static()
            && !m.is_private()
            && table
                .with_class_sym(Symbol::OBJECT, |obj| {
                    obj.methods.iter().any(|parent| {
                        parent.is_public()
                            && parent.name == m.name
                            && erased_params_eq(&parent.params, &m.params)
                    })
                })
                .unwrap_or(false)
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "default method {} overrides a member of java.lang.Object",
                        m.name
                    ),
                )
                .with_help(
                    "remove the `default` modifier or rename this method; interfaces cannot provide default implementations of `java.lang.Object` methods",
                ),
            );
        }
        let Some(matching_inherited) = inherited_by_name.get(&m.name) else {
            continue;
        };
        for &idx in matching_inherited {
            let Some((sup_m, sup_params, sup_ret)) =
                inherited.get(idx).and_then(|item| item.resolve(&owners))
            else {
                continue;
            };
            if sup_params.len() != m.params.len() {
                continue;
            }
            if !erased_params_eq(&m.params, sup_params)
                && !erased_params_eq(&m.params, &sup_m.params)
            {
                continue;
            }

            if !is_subsignature(m, &m.params, sup_m, sup_params) {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "name clash: {} and {} in {} have the same erasure, yet neither overrides the other",
                        m.name,
                        sup_m.name,
                        sup_m.owner.replace('/', ".")
                    ),
                )
                .with_help("change the method name or parameter types to avoid an erasure clash");
                if !sup_m.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sup_m.span,
                        "conflicting supertype method declared here",
                    ));
                }
                diagnostics.push(diag);
                continue;
            }

            // Static vs instance clash
            if m.is_static() && !sup_m.is_static() {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "{} in {} cannot override {} in {}: overriding method is static",
                        m.name,
                        cls.simple_name,
                        sup_m.name,
                        sup_m.owner.replace('/', ".")
                    ),
                )
                .with_help(format!(
                    "remove `static` from `{}` to override the instance method, or rename it",
                    m.name
                ));
                if !sup_m.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sup_m.span,
                        "overridden instance method declared here",
                    ));
                }
                diagnostics.push(diag);
                continue;
            }
            if !m.is_static() && sup_m.is_static() {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "{} in {} cannot override {} in {}: overridden method is static",
                        m.name,
                        cls.simple_name,
                        sup_m.name,
                        sup_m.owner.replace('/', ".")
                    ),
                )
                .with_help(format!(
                    "declare `{}` as `static` to hide `{}.{}`, or rename it",
                    m.name,
                    sup_m.owner.replace('/', "."),
                    sup_m.name
                ));
                if !sup_m.span.file.is_synthetic() {
                    diag = diag
                        .with_label(Label::secondary(sup_m.span, "static method declared here"));
                }
                diagnostics.push(diag);
                continue;
            }
            // JLS §8.4.8.2 / §8.4.8.3: static method hiding must also satisfy final, access,
            // return-type substitutability, and throws rules (only bridge emission is skipped).
            let is_hiding = m.is_static();

            // Final override / hide check
            if sup_m.is_final() {
                let verb = if is_hiding { "hide" } else { "override" };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "{} in {} cannot {verb} {} in {}: overridden method is final",
                        m.name,
                        cls.simple_name,
                        sup_m.name,
                        sup_m.owner.replace('/', ".")
                    ),
                )
                .with_help(format!(
                    "remove `final` from `{}.{}` or rename this method",
                    sup_m.owner.replace('/', "."),
                    sup_m.name
                ));
                if !sup_m.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sup_m.span,
                        "overridden `final` method declared here",
                    ));
                }
                diagnostics.push(diag);
            }

            // Access privilege check (`public` > `protected` > package > `private`)
            if visibility_rank(m.access_flags) < visibility_rank(sup_m.access_flags) {
                let verb = if is_hiding { "hide" } else { "override" };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "{} in {} cannot {verb} {} in {}: attempting to assign weaker access privileges",
                        m.name,
                        cls.simple_name,
                        sup_m.name,
                        sup_m.owner.replace('/', ".")
                    ),
                )
                .with_help(format!(
                    "give `{}` at least `{}` visibility",
                    m.name,
                    visibility_name(sup_m.access_flags)
                ));
                if !sup_m.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sup_m.span,
                        format!(
                            "overridden method is `{}` here",
                            visibility_name(sup_m.access_flags)
                        ),
                    ));
                }
                diagnostics.push(diag);
            }

            // Return type compatibility (JLS §8.4.5: identical primitives/void or covariant reference return)
            let ret_ok = return_substitutable(table, m, &m.return_type, sup_m, sup_ret);
            check_override_throws(table, m, sup_m, m.span, diagnostics);
            if !ret_ok {
                let verb = if is_hiding { "hide" } else { "override" };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    m.span,
                    format!(
                        "{} in {} cannot {verb} {} in {}: return type {} is not compatible with {}",
                        m.name,
                        cls.simple_name,
                        sup_m.name,
                        sup_m.owner.replace('/', "."),
                        m.return_type,
                        sup_ret
                    ),
                )
                .with_help(format!(
                    "change the return type to `{sup_ret}` or a compatible subtype"
                ));
                if !sup_m.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        sup_m.span,
                        format!("overridden method returns `{sup_ret}` here"),
                    ));
                }
                diagnostics.push(diag);
            }
            if is_hiding {
                continue;
            }

            // Bridge method needed whenever supertype's erased JVM descriptor differs from subclass's descriptor!
            let can_forward = !m.is_private() && (cls.is_interface() || !m.is_abstract());
            if can_forward
                && sup_m.descriptor != m.descriptor
                && is_bridge_compatible(table, sup_m, m)
            {
                let already_declared = cls
                    .methods
                    .iter()
                    .any(|dm| dm.name == m.name && dm.descriptor == sup_m.descriptor);
                if inherited_overload(sup_m, sup_params) {
                    diagnostics.push(Diagnostic::error(
                        DiagnosticCode::OVERRIDE,
                        m.span,
                        format!(
                            "name clash: bridge for {} would override an inherited overload",
                            m.name
                        ),
                    ));
                } else if !already_declared
                    && register_bridge(
                        &mut bridge_targets,
                        sup_m.descriptor,
                        m,
                        m.span,
                        diagnostics,
                    )
                {
                    bridges.push(BridgeMethod {
                        name: m.name.as_str().to_string(),
                        bridge_descriptor: sup_m.descriptor.as_str().to_string(),
                        target_descriptor: m.descriptor.as_str().to_string(),
                        bridge_params: sup_m.params.iter().map(Type::erasure).collect(),
                        target_params: m.params.iter().map(Type::erasure).collect(),
                        target_return: m.return_type.erasure(),
                        is_interface: cls.is_interface(),
                        access_flags: m.access_flags & (0x0007 | 0x0080),
                        target_owner: None,
                    });
                }
            }
        }
    }

    // An inherited class method can implement a newly introduced interface.
    // Only maximally specific defaults participate when no class method wins.
    let mut defaults =
        indexmap::IndexMap::<ErasedSig, InheritedReturns<'_>, ahash::RandomState>::default();
    let mut concrete_sigs: AHashSet<ErasedSig> = AHashSet::new();
    let mut overridden_defaults = AHashSet::new();
    for item in &inherited {
        if !item.is_interface {
            continue;
        }
        let Some((sup, params, sup_ret)) = item.resolve(&owners) else {
            continue;
        };
        if sup.is_static() {
            continue;
        }
        let declared_match = if let Some(indices) = cls.method_indices_by_name(sup.name) {
            indices.iter().any(|&i| {
                cls.methods
                    .get(i as usize)
                    .is_some_and(|m| erased_params_eq(&m.params, params))
            })
        } else {
            cls.methods
                .iter()
                .any(|m| m.name == sup.name && erased_params_eq(&m.params, params))
        };
        if declared_match {
            continue;
        }
        let bucket = inherited_by_name
            .get(&sup.name)
            .map_or(&[][..], SmallVec::as_slice);
        if let Some((m, class_params, implementation_return)) = bucket
            .iter()
            .filter_map(|&i| inherited.get(i))
            .filter(|cand| !cand.is_interface)
            .filter_map(|cand| cand.resolve(&owners))
            .find(|(_, cparams, _)| erased_params_eq(cparams, params))
        {
            overridden_defaults.insert((sup.owner, sup.name, sup.descriptor));
            if m.is_static() {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    cls.name_span,
                    format!(
                        "static method {} in {} cannot implement instance method in {}",
                        m.name, m.owner, sup.owner
                    ),
                ));
                continue;
            }
            // JLS §8.4.8.4: when both the inherited superclass method and the inherited interface
            // method are `abstract`, check erasure clash and route them to multi-abstract
            // return-substitutability checking without rejecting on incompatible `throws`.
            if m.is_abstract() && sup.is_abstract() {
                if !is_subsignature(m, class_params, sup, params)
                    && !is_subsignature(sup, params, m, class_params)
                {
                    let m_owner_dot = m.owner.replace('/', ".");
                    let sup_owner_dot = sup.owner.replace('/', ".");
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::OVERRIDE,
                            cls.name_span,
                            format!(
                                "name clash: inherited methods {} in {m_owner_dot} and {sup_owner_dot} have the same erasure",
                                m.name
                            ),
                        )
                        .with_help(
                            "override the method or unify the inherited generic signatures",
                        ),
                    );
                    continue;
                }
                let key: ErasedSig = (sup.name, erased_params_sig(params));
                let group = defaults.entry(key).or_default();
                if !group.iter().any(|&(existing, _)| {
                    existing.owner == m.owner && existing.descriptor == m.descriptor
                }) {
                    group.push((m, implementation_return));
                }
                group.push((sup, sup_ret));
                continue;
            }
            if !cls.is_interface() && !m.is_public() {
                let m_owner_dot = m.owner.replace('/', ".");
                let sup_owner_dot = sup.owner.replace('/', ".");
                let mut diag = Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    cls.name_span,
                    format!(
                        "{} in {m_owner_dot} cannot implement {} in {sup_owner_dot}: attempting to assign weaker access privileges",
                        m.name, sup.name
                    ),
                )
                .with_help(format!(
                    "override `{}` as `public` in `{}`",
                    m.name, cls.simple_name
                ));
                if !sup.span.file.is_synthetic() {
                    diag = diag
                        .with_label(Label::secondary(sup.span, "interface method declared here"));
                }
                diagnostics.push(diag);
                continue;
            }
            if !is_subsignature(m, class_params, sup, params) {
                let m_owner_dot = m.owner.replace('/', ".");
                let sup_owner_dot = sup.owner.replace('/', ".");
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::OVERRIDE,
                        cls.name_span,
                        format!(
                            "name clash: inherited methods {} in {m_owner_dot} and {sup_owner_dot} have the same erasure",
                            m.name
                        ),
                    )
                    .with_help("override the method or unify the inherited generic signatures"),
                );
                continue;
            }
            let ret_ok = return_substitutable(table, m, implementation_return, sup, sup_ret);
            if !ret_ok {
                diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::OVERRIDE,
                        cls.name_span,
                        format!(
                            "inherited return type {implementation_return} of {} is incompatible with {sup_ret}",
                            m.name
                        ),
                    )
                    .with_help(format!(
                        "override `{}` with a return type compatible with `{sup_ret}`",
                        m.name
                    )),
                );
            }
            check_override_throws(table, m, sup, cls.name_span, diagnostics);
            // The substituted signature above decides compatibility. The inherited JVM
            // descriptor can return a wider type, e.g. Object for B<String>.get().
            if ret_ok
                && !m.is_abstract()
                // A superclass which already implements this interface supplies
                // its own erased bridge, e.g. Enum.compareTo(Object).
                && !is_erased_subtype(table, m.owner, sup.owner)
                && m.descriptor != sup.descriptor
                && !cls
                    .methods
                    .iter()
                    .any(|d| d.name == sup.name && d.descriptor == sup.descriptor)
                && !inherited_overload(sup, params)
                && register_bridge(
                    &mut bridge_targets,
                    sup.descriptor,
                    m,
                    cls.name_span,
                    diagnostics,
                )
            {
                bridges.push(BridgeMethod {
                    name: m.name.to_string(),
                    bridge_descriptor: sup.descriptor.to_string(),
                    target_descriptor: m.descriptor.to_string(),
                    bridge_params: sup.params.iter().map(Type::erasure).collect(),
                    target_params: m.params.iter().map(Type::erasure).collect(),
                    target_return: m.return_type.erasure(),
                    is_interface: cls.is_interface(),
                    access_flags: m.access_flags & (0x0007 | 0x0080),
                    target_owner: cls.super_class.as_ref().map(Type::internal_symbol),
                });
            }
            continue;
        }
        // A superclass can implement I<T>.accept(T) with accept(Object) by
        // erasure. Specializing that superclass preserves the implementation.
        if bucket
            .iter()
            .filter_map(|&i| inherited.get(i))
            .filter(|cand| !cand.is_interface)
            .filter_map(|cand| cand.resolve(&owners))
            .find(|(_, ps, _)| erased_params_eq(ps, &sup.params))
            .is_some_and(|(m, ps, _)| {
                !m.is_static()
                    && !m.is_abstract()
                    && is_subsignature(m, ps, sup, &sup.params)
                    && is_erased_subtype(table, m.owner, sup.owner)
            })
        {
            overridden_defaults.insert((sup.owner, sup.name, sup.descriptor));
            concrete_sigs.insert((sup.name, erased_params_sig(params)));
            continue;
        }
        if bucket
            .iter()
            .filter_map(|&i| inherited.get(i))
            .filter(|cand| cand.is_interface)
            .filter_map(|cand| cand.resolve(&owners))
            .any(|(cm, cparams, _)| {
                cm.owner != sup.owner
                    && erased_params_eq(cparams, params)
                    && is_erased_subtype(table, cm.owner, sup.owner)
            })
        {
            overridden_defaults.insert((sup.owner, sup.name, sup.descriptor));
            continue;
        }
        if bucket
            .iter()
            .filter_map(|&i| inherited.get(i))
            .filter_map(|cand| cand.resolve(&owners))
            .any(|(other, ps, _)| {
                other.owner != sup.owner
                    && (erased_params_eq(ps, params)
                        || erased_params_eq(&other.params, &sup.params))
                    && !is_subsignature(other, ps, sup, params)
                    && !is_subsignature(sup, params, other, ps)
            })
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    cls.name_span,
                    format!(
                        "name clash: inherited methods {} have the same erasure",
                        sup.name
                    ),
                )
                .with_help("override the method or unify the inherited interface type arguments"),
            );
            continue;
        }
        let key: ErasedSig = (sup.name, erased_params_sig(params));
        let group = defaults.entry(key).or_default();
        if let Some(&(other, _)) = group.first()
            && other.owner != sup.owner
            && !(sup.is_abstract() && other.is_abstract())
        {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::OVERRIDE,
                    cls.name_span,
                    format!(
                        "inherits {} for {} from {} and {}",
                        if sup.is_abstract() || other.is_abstract() {
                            "abstract and default methods"
                        } else {
                            "unrelated defaults"
                        },
                        sup.name,
                        other.owner.replace('/', "."),
                        sup.owner.replace('/', ".")
                    ),
                )
                .with_help(format!(
                    "override `{}` and delegate explicitly via `<Interface>.super.{}(...)`",
                    sup.name, sup.name
                )),
            );
            continue;
        }
        group.push((sup, sup_ret));
    }

    // JLS §8.4.8.4: one inherited method must be return-type-substitutable
    // for every other declaration, regardless of the order of the interfaces.
    for group in defaults.values().filter(|g| g.len() > 1) {
        if group.iter().any(|&(m, ret)| {
            group
                .iter()
                .all(|&(parent, required)| return_substitutable(table, m, ret, parent, required))
        }) {
            continue;
        }
        if let Some(((other, other_ret), (sup, sup_ret))) = group.iter().find_map(|&(a, ra)| {
            group
                .iter()
                .copied()
                .find(|&(b, rb)| {
                    !return_substitutable(table, a, ra, b, rb)
                        && !return_substitutable(table, b, rb, a, ra)
                })
                .map(|pair| ((a, ra), pair))
        }) {
            diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::OVERRIDE,
                        cls.name_span,
                        format!(
                            "types {} and {} are incompatible; both define {}, but with unrelated return types ({} and {})",
                            other.owner.replace('/', "."),
                            sup.owner.replace('/', "."),
                            sup.name,
                            other_ret,
                            sup_ret
                        ),
                    )
                    .with_help(format!(
                        "override `{}` with a compatible return type, or change the inherited return types",
                        sup.name
                    )),
                );
        }
    }

    // JLS §13.1: Public visibility bridges for public non-final methods inherited from a
    // non-public superclass (when no intervening public superclass already exposes them).
    if (cls.is_public() || cls.source_modifiers.contains(ModifierFlags::PROTECTED))
        && !cls.is_interface()
        && let Some(direct_super_sym) = cls.super_class.as_ref().map(Type::internal_symbol)
        && table
            .with_class_sym(direct_super_sym, |sc| !sc.is_public())
            .unwrap_or(false)
    {
        // The nearest declaration hides farther ones even if it cannot itself
        // be exposed by a bridge (in particular, a final override).
        let mut seen = AHashSet::new();
        for item in &inherited {
            if item.is_interface {
                continue;
            }
            let Some((m, _, _)) = item.resolve(&owners) else {
                continue;
            };
            if !seen.insert((m.name, m.descriptor))
                || m.is_static()
                || m.is_abstract()
                || m.is_final()
                || !m.is_public()
            {
                continue;
            }
            let owner_is_non_public_same_pkg = table
                .with_class_sym(m.owner, |owner_cls| {
                    !owner_cls.is_public() && owner_cls.package == cls.package
                })
                .unwrap_or(false);
            if !owner_is_non_public_same_pkg {
                continue;
            }
            // Verify there is no intervening public superclass between `cls` and `m.owner`.
            let mut cur = Some(direct_super_sym);
            let mut exposed_by_public_super = false;
            let mut hops = 0usize;
            while let Some(c) = cur
                && c != m.owner
                && hops < 64
            {
                hops += 1;
                if let Some((is_pub, next_super)) = table.with_class_sym(c, |cs| {
                    (
                        cs.is_public(),
                        cs.super_class.as_ref().map(Type::internal_symbol),
                    )
                }) {
                    if is_pub {
                        exposed_by_public_super = true;
                        break;
                    }
                    cur = next_super;
                } else {
                    break;
                }
            }
            if exposed_by_public_super {
                continue;
            }
            let key = (m.name, m.descriptor);
            let already_declared = cls
                .methods
                .iter()
                .any(|dm| dm.name == m.name && dm.descriptor == m.descriptor);
            if !already_declared
                && let std::collections::hash_map::Entry::Vacant(entry) = bridge_targets.entry(key)
            {
                entry.insert(m.descriptor);
                let erased_params: Vec<Type> = m.params.iter().map(Type::erasure).collect();
                bridges.push(BridgeMethod {
                    name: m.name.as_str().to_string(),
                    bridge_descriptor: m.descriptor.as_str().to_string(),
                    target_descriptor: m.descriptor.as_str().to_string(),
                    bridge_params: erased_params.clone(),
                    target_params: erased_params,
                    target_return: m.return_type.erasure(),
                    is_interface: false,
                    access_flags: 0x0001 | (m.access_flags & 0x0080),
                    target_owner: Some(direct_super_sym),
                });
            }
        }
    }
    if must_implement_abstract && !has_error_supertype {
        // Build set of concrete signatures implemented in `cls` or any superclass/default interface method.

        for m in &cls.methods {
            if !m.is_abstract() && !m.is_static() && !m.is_constructor() {
                concrete_sigs.insert((m.name, erased_params_sig(&m.params)));
            }
        }
        // Class declarations are visited nearest first. An abstract redeclaration
        // hides the concrete method farther up the superclass chain.
        let mut class_signatures: AHashSet<ErasedSig> = AHashSet::new();
        for item in &inherited {
            let Some((im, iparams, _)) = item.resolve(&owners) else {
                continue;
            };
            let subst_params_sig = erased_params_sig(iparams);
            if !item.is_interface && !class_signatures.insert((im.name, subst_params_sig.clone())) {
                continue;
            }
            if !im.is_abstract()
                && !im.is_static()
                && !overridden_defaults.contains(&(im.owner, im.name, im.descriptor))
            {
                concrete_sigs.insert((im.name, subst_params_sig));
            }
        }
        let mut reported_missing: AHashSet<ErasedSig> = AHashSet::new();
        // Also check abstract methods declared directly on a concrete enum (with no constants or a bodyless constant).
        if cls.kind == ClassKind::Enum {
            for m in &cls.methods {
                if !m.is_abstract() || m.is_static() {
                    continue;
                }
                let sig = (m.name, erased_params_sig(&m.params));
                if reported_missing.insert(sig) {
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::OVERRIDE,
                        cls.name_span,
                        format!(
                            "{} is not abstract and does not override abstract method {} in {}",
                            cls.simple_name,
                            m.name,
                            cls.internal_name.replace('/', ".")
                        ),
                    )
                    .with_help(format!(
                        "provide a constant-specific class body overriding `{}` for every enum constant, or make `{}` non-abstract",
                        m.name, m.name
                    ));
                    if !m.span.file.is_synthetic() {
                        diag = diag.with_label(Label::secondary(
                            m.span,
                            format!("abstract method `{}` declared here", m.name),
                        ));
                    }
                    diagnostics.push(diag);
                }
            }
        }
        // Check each inherited abstract method.
        // Class declarations are visited nearest first. An abstract redeclaration
        // hides the concrete method farther up the superclass chain.
        let mut class_signatures: AHashSet<ErasedSig> = AHashSet::new();
        let mut missing_diags: Vec<Diagnostic> = Vec::new();
        let mut omitted_missing: usize = 0;
        let class_display = if cls.simple_name.is_empty() {
            let base = cls
                .interfaces
                .first()
                .or(cls.super_class.as_ref())
                .map_or_else(
                    || "Object".to_string(),
                    |t| {
                        let s = t.internal_symbol();
                        s.rsplit('/').next().unwrap_or(s.as_str()).replace('$', ".")
                    },
                );
            format!("<anonymous {base}>")
        } else {
            cls.simple_name.to_string()
        };
        for item in &inherited {
            let Some((im, iparams, iret)) = item.resolve(&owners) else {
                continue;
            };
            let subst_params_sig = erased_params_sig(iparams);
            if !item.is_interface && !class_signatures.insert((im.name, subst_params_sig.clone())) {
                continue;
            }
            if !im.is_abstract() || im.is_static() {
                continue;
            }
            // Local records receive these methods during emission. Ordinary
            // abstract superclasses can still require explicit implementations.
            if (item.is_interface || (cls.kind == ClassKind::Record && im.owner == Symbol::RECORD))
                && matches!(
                    (im.name.as_str(), im.descriptor.as_str()),
                    ("toString", "()Ljava/lang/String;")
                        | ("equals", "(Ljava/lang/Object;)Z")
                        | ("hashCode", "()I")
                )
            {
                continue;
            }
            let subst_sig: ErasedSig = (im.name, subst_params_sig);
            if !concrete_sigs.contains(&subst_sig) && reported_missing.insert(subst_sig) {
                if missing_diags.len() >= 8 {
                    omitted_missing += 1;
                    continue;
                }
                let param_types: String = iparams
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let help = if cls.simple_name.is_empty() {
                    format!(
                        "implement `{}({param_types})` in this anonymous class",
                        im.name
                    )
                } else {
                    format!(
                        "implement `{}({param_types})` in `{}`, or declare `{}` as `abstract`",
                        im.name, cls.simple_name, cls.simple_name
                    )
                };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::UNIMPLEMENTED_ABSTRACT,
                    cls.name_span,
                    format!(
                        "{class_display} is not abstract and does not override abstract method {}({param_types}) in {}",
                        im.name,
                        im.owner.replace('/', ".")
                    ),
                )
                .with_help(help);
                if !im.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        im.span,
                        format!("abstract method `{}` declared here", im.name),
                    ));
                }
                let enum_needs_semi = cls.kind == ClassKind::Enum
                    && !cls.enum_constants.is_empty()
                    && cls.methods.iter().all(|m| {
                        m.is_bridge_or_synthetic()
                            || matches!(
                                m.name.as_str(),
                                "values" | "valueOf" | "<init>" | "<clinit>"
                            )
                    })
                    && cls.fields.iter().all(|f| {
                        f.span.file.is_synthetic()
                            || cls.enum_constants.iter().any(|c| c == f.name.as_str())
                    });
                if !cls.span.file.is_synthetic()
                    && cls.span.range.end > cls.span.range.start
                    && !enum_needs_semi
                {
                    let insert_off = cls.span.range.end.saturating_sub(1);
                    let stub_vis = if im.is_public() {
                        "public "
                    } else if im.is_protected() {
                        "protected "
                    } else {
                        ""
                    };
                    let stub_generics = if im.type_params.is_empty() {
                        String::new()
                    } else {
                        let tps: String = im
                            .type_params
                            .iter()
                            .map(|tp| {
                                let bounds: Vec<String> = tp
                                    .bounds
                                    .iter()
                                    .filter(|b| {
                                        !matches!(
                                            b,
                                            Type::Class(c) if c.internal_name == Symbol::OBJECT && c.args.is_empty()
                                        )
                                    })
                                    .map(format_stub_type)
                                    .collect();
                                if bounds.is_empty() {
                                    tp.name.to_string()
                                } else {
                                    format!("{} extends {}", tp.name, bounds.join(" & "))
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("<{tps}> ")
                    };
                    let stub_params: String = iparams
                        .iter()
                        .enumerate()
                        .map(|(idx, ty)| format!("{} arg{idx}", format_stub_type(ty)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let stub_ret = format_stub_type(iret);
                    let stub = format!(
                        "\n    @Override\n    {stub_vis}{stub_generics}{stub_ret} {}({stub_params}) {{\n        throw new UnsupportedOperationException();\n    }}\n",
                        im.name
                    );
                    diag = diag.with_suggestion(Suggestion::new(
                        crate::span::Span::new(
                            cls.span.file,
                            TextRange::new(insert_off, insert_off),
                        ),
                        stub,
                        format!("implement abstract method `{}`", im.name),
                        Applicability::HasPlaceholders,
                    ));
                }
                missing_diags.push(diag);
            }
        }
        if omitted_missing > 0
            && let Some(last) = missing_diags.last_mut()
        {
            last.notes.push(format!(
                "{omitted_missing} additional unimplemented abstract {} omitted",
                if omitted_missing == 1 {
                    "method"
                } else {
                    "methods"
                }
            ));
        }
        for diag in missing_diags {
            diagnostics.push(diag);
        }
    }

    // Ensure concrete descriptor matches erased descriptor when needed.
    let _ = method_descriptor;
    bridges
}

fn return_substitutable(
    table: &SymbolTable,
    m: &MethodSymbol,
    ret: &Type,
    parent: &MethodSymbol,
    required: &Type,
) -> bool {
    if ret == required || ret.is_error() || required.is_error() {
        return true;
    }
    if !ret.is_reference() || !required.is_reference() {
        return false;
    }
    if is_subtype_unchecked(table, ret, required) {
        return true;
    }
    // A legacy non-generic signature may override the erasure of a generic method (JLS §8.4.5:
    // covariant subtype of the erased return type is permitted).
    if m.type_params.is_empty() {
        return !parent.type_params.is_empty()
            && is_subtype_unchecked(table, ret, &required.erasure());
    }
    if m.type_params.len() != parent.type_params.len() {
        return false;
    }
    // Adapt corresponding method type parameters before comparing return types.
    let (vars, subst) = build_method_tv_adaptation(m, parent);
    let adapted_ret = subst_method_tvs(ret, &vars, variable_owner(m));
    let adapted_required = subst_method_tvs(required, &subst, variable_owner(parent));
    is_subtype_unchecked(table, &adapted_ret, &adapted_required)
}

fn check_override_throws(
    table: &SymbolTable,
    m: &MethodSymbol,
    parent: &MethodSymbol,
    span: crate::Span,
    diagnostics: &mut DiagnosticBag,
) {
    let (adapted_m_throws, adapted_parent_throws): (Vec<Type>, Vec<Type>) =
        if !m.type_params.is_empty() && m.type_params.len() == parent.type_params.len() {
            let (vars, subst) = build_method_tv_adaptation(m, parent);
            (
                m.throws
                    .iter()
                    .map(|t| subst_method_tvs(t, &vars, variable_owner(m)))
                    .collect(),
                parent
                    .throws
                    .iter()
                    .map(|t| subst_method_tvs(t, &subst, variable_owner(parent)))
                    .collect(),
            )
        } else {
            (m.throws.clone(), parent.throws.clone())
        };
    for thrown in &adapted_m_throws {
        if super::env::is_checked_exception(table, thrown)
            && !adapted_parent_throws
                .iter()
                .any(|a| a.is_error() || is_subtype(table, thrown, a))
        {
            let parent_owner_dot = parent.owner.replace('/', ".");
            let mut diag = Diagnostic::error(
                DiagnosticCode::OVERRIDE,
                span,
                format!(
                    "{} cannot override {} in {parent_owner_dot}: overridden method does not throw {thrown}",
                    m.name, parent.name
                ),
            )
            .with_help(format!(
                "handle `{thrown}` inside `{}` instead of throwing it, or add `throws {thrown}` to `{parent_owner_dot}.{}`",
                m.name, parent.name
            ));
            if !parent.span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    parent.span,
                    "overridden method declared here",
                ));
            }
            diagnostics.push(diag);
        }
    }
}

pub(super) const fn visibility_rank(flags: u16) -> u8 {
    if (flags & 0x0001) != 0 {
        3 // public
    } else if (flags & 0x0004) != 0 {
        2 // protected
    } else if (flags & 0x0002) != 0 {
        0 // private
    } else {
        1 // package-private
    }
}

const fn visibility_name(flags: u16) -> &'static str {
    if (flags & 0x0001) != 0 {
        "public"
    } else if (flags & 0x0004) != 0 {
        "protected"
    } else if (flags & 0x0002) != 0 {
        "private"
    } else {
        "package-private"
    }
}

fn format_stub_type(ty: &Type) -> String {
    match ty {
        Type::Primitive(p) => Type::Primitive(*p).to_string(),
        Type::Void => "void".to_string(),
        Type::Array(elem) => format!("{}[]", format_stub_type(elem)),
        Type::TypeVar(tv) => tv.name.to_string(),
        Type::Class(c) => {
            let dot = c.internal_name.replace(['/', '$'], ".");
            let short = dot
                .strip_prefix("java.lang.")
                .filter(|rest| !rest.contains('.'))
                .unwrap_or(&dot);
            if c.args.is_empty() {
                short.to_string()
            } else {
                let args: String = c
                    .args
                    .iter()
                    .map(|a| match a {
                        TypeArg::Exact(t) => format_stub_type(t),
                        TypeArg::Wildcard { upper, lower } => {
                            if let Some(u) = upper {
                                format!("? extends {}", format_stub_type(u))
                            } else if let Some(l) = lower {
                                format!("? super {}", format_stub_type(l))
                            } else {
                                "?".to_string()
                            }
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{short}<{args}>")
            }
        }
        _ => ty.to_string(),
    }
}

/// Return `true` iff a JVM bridge method with `sup_m`'s erased signature can validly delegate to `m`
/// (each parameter either matches identically or narrows via a reference `checkcast`, and return types
/// are either identical or covariant references). Prevents unrelated primitive overloads (e.g.
/// `Sink.accept(int)` vs `Sink.accept(T)`) from producing invalid cross-category bridge methods.
fn is_bridge_compatible(table: &SymbolTable, sup_m: &MethodSymbol, m: &MethodSymbol) -> bool {
    if sup_m.params.len() != m.params.len() {
        return false;
    }
    for (sp, mp) in sup_m.params.iter().zip(m.params.iter()) {
        let se = sp.erasure();
        let me = mp.erasure();
        if se == me {
            continue;
        }
        if !(se.is_reference()
            && me.is_reference()
            && is_erased_subtype(table, me.internal_symbol(), se.internal_symbol()))
        {
            return false;
        }
    }
    let sr = sup_m.return_type.erasure();
    let mr = m.return_type.erasure();
    if sr == mr {
        return true;
    }
    sr.is_reference()
        && mr.is_reference()
        && is_erased_subtype(table, mr.internal_symbol(), sr.internal_symbol())
}
