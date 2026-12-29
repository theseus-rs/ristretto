//! Phases 1 & 2 of semantic analysis: entering types, building import scopes, and resolving
//! class/interface/enum/record headers, fields, methods, constructors, and supertypes.

use crate::ast::{
    AstArena, Block, ClassDecl, CompilationUnit, CompilationUnitKind, EnumDecl, ExprId, ExprKind,
    ForInit, ImportKind, InterfaceDecl, LambdaBody, MemberDecl, ModifierFlags, RecordDecl, Stmt,
    StmtId, SwitchArmBody, TryResource, TypeDecl, TypeParam, TypeRef, WildcardBound,
};
use crate::diagnostic::{
    Applicability, Diagnostic, DiagnosticBag, DiagnosticCode, Label, Suggestion,
    boxed_wrapper_suggestion, suggest_common_jdk_import, suggest_similar_name,
};
use crate::intern::Symbol;
use crate::sema::const_eval::{ConstValue, eval_const_expr};
use crate::sema::env::{
    ClassKind, ClassSymbol, FieldSymbol, ImportScope, MethodSymbol, RecordCompSymbol,
    SourceModuleInfo, SymbolTable, TypeParamSymbol, class_access_flags, field_access_flags,
    method_access_flags,
};
use crate::span::{SourceFile, TextRange};
use crate::types::{ClassType, Type, TypeArg, TypeVar, method_descriptor};
use ahash::{AHashMap, AHashSet};
use std::sync::Arc;

/// Resolve a [`SourceFile`] by its stable [`FileId`](crate::span::FileId), using an O(1) index fast path when
/// `files[id.index()].id == id` and falling back to a linear scan when workspace files are stored
/// in path order rather than `FileId` insertion order.
#[must_use]
pub(crate) fn find_file(files: &[SourceFile], id: crate::span::FileId) -> Option<&SourceFile> {
    files
        .get(id.index())
        .filter(|f| f.id == id)
        .or_else(|| files.iter().find(|f| f.id == id))
}

/// Derive the implicit class name for a JEP 512 compact source file from its filename (e.g. `Main.java` -> `"Main"`).
#[must_use]
pub fn compact_class_name(file: &SourceFile) -> String {
    file.path()
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Main")
        .to_string()
}

/// Establish module ownership before indexing any class names.
#[expect(
    clippy::too_many_lines,
    reason = "Module entry collects descriptors, ownership, and patch roots"
)]
pub(crate) fn enter_modules<U: std::borrow::Borrow<CompilationUnit>>(
    units: &[U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    for unit_ref in units {
        let unit = unit_ref.borrow();
        let file_id = unit.file_id;
        if let CompilationUnitKind::Modular(mdecl) = &unit.kind {
            let mod_name = mdecl.name.to_dotted();
            if let Some(prev) = table.source_modules.get(&mod_name) {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::DUPLICATE,
                    mdecl.name.span,
                    format!("duplicate module: {mod_name}"),
                )
                .with_help("remove or rename the duplicate `module` declaration");
                if !prev.span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        prev.span,
                        format!("previous definition of module `{mod_name}` here"),
                    ));
                }
                diagnostics.push(diag);
            } else {
                let requires = mdecl
                    .directives
                    .iter()
                    .filter_map(|d| match d {
                        crate::ast::ModuleDirective::Requires { module, .. } => {
                            Some(module.to_dotted())
                        }
                        _ => None,
                    })
                    .collect();
                Arc::make_mut(&mut table.source_modules).insert(
                    mod_name.clone(),
                    SourceModuleInfo {
                        packages: AHashSet::new(),
                        name: mod_name,
                        file_id,
                        span: mdecl.name.span,
                        body_close_offset: (mdecl.span.range.end > mdecl.span.range.start)
                            .then(|| mdecl.span.range.end.saturating_sub(1)),
                        requires,
                        transitive: mdecl
                            .directives
                            .iter()
                            .filter_map(|d| match d {
                                crate::ast::ModuleDirective::Requires {
                                    is_transitive: true,
                                    module,
                                    ..
                                } => Some(module.to_dotted()),
                                _ => None,
                            })
                            .collect(),
                        exports: mdecl
                            .directives
                            .iter()
                            .filter_map(|d| match d {
                                crate::ast::ModuleDirective::Exports { package, to, .. } => Some((
                                    package.to_internal(),
                                    to.iter()
                                        .map(crate::ast::QualifiedName::to_dotted)
                                        .collect(),
                                )),
                                _ => None,
                            })
                            .collect(),
                    },
                );
            }
        }
    }
    // A multi-module invocation can have a different requester for every source file.
    if !table.source_modules.is_empty() {
        let mut root_map: AHashMap<&std::path::Path, &str> =
            AHashMap::with_capacity(table.source_modules.len());
        let mut single_module: Option<&str> = None;
        for module in table.source_modules.values() {
            let descriptor = files
                .get(module.file_id.index())
                .filter(|f| f.id == module.file_id)
                .or_else(|| files.iter().find(|f| f.id == module.file_id));
            if let Some(desc) = descriptor
                && let Some(parent) = desc.path.parent()
            {
                root_map.insert(parent, module.name.as_str());
                single_module = Some(module.name.as_str());
            }
        }
        let fm = Arc::make_mut(&mut table.file_modules);
        fm.reserve(files.len());
        if root_map.len() == 1
            && let Some(name) = single_module
        {
            for file in files {
                fm.insert(file.id, name.to_owned());
            }
        } else {
            for file in files {
                let mut cur = file.path.parent();
                while let Some(dir) = cur {
                    if let Some(&owner) = root_map.get(dir) {
                        fm.insert(file.id, owner.to_owned());
                        break;
                    }
                    cur = dir.parent();
                }
            }
        }
        table.finalize_module_reads(diagnostics);
    } else if let Some((pkg, first, second)) = table.classpath.unnamed_split_package() {
        diagnostics.push(Diagnostic::error(
            DiagnosticCode::DUPLICATE,
            crate::Span::SYNTHETIC,
            format!(
                "the unnamed module reads package {} from both {first} and {second}",
                pkg.replace('/', ".")
            ),
        ));
    }

    if !table.classpath.patch_roots.is_empty() {
        let fm = Arc::make_mut(&mut table.file_modules);
        for (root, owner) in &table.classpath.patch_roots {
            for file in files {
                if file.path.starts_with(root) {
                    fm.insert(file.id, owner.clone());
                }
            }
        }
    }
}

/// Phase 1: Enter source-declared types and build per-file import scopes.
pub fn enter_types(
    units: &[CompilationUnit],
    files: &[SourceFile],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    enter_modules(units, files, table, diagnostics);
    enter_scoped_types(
        units,
        files,
        table,
        crate::SourceVersion::Java25,
        diagnostics,
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "Phase 1 parallel unit entry plus import refinement and validation"
)]
pub(crate) fn enter_scoped_types<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    version: crate::SourceVersion,
    diagnostics: &mut DiagnosticBag,
) {
    let enter_one = |u: &U| -> (
        crate::span::FileId,
        ImportScope,
        Vec<ClassSymbol>,
        Vec<Diagnostic>,
    ) { enter_unit_types(u.borrow(), files, table) };

    #[cfg(not(target_family = "wasm"))]
    let unit_batches: Vec<(
        crate::span::FileId,
        ImportScope,
        Vec<ClassSymbol>,
        Vec<Diagnostic>,
    )> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| units.par_iter().map(enter_one).collect())
        } else {
            units.iter().map(enter_one).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let unit_batches: Vec<(
        crate::span::FileId,
        ImportScope,
        Vec<ClassSymbol>,
        Vec<Diagnostic>,
    )> = units.iter().map(enter_one).collect();

    let total_classes: usize = unit_batches.iter().map(|(_, _, cls, _)| cls.len()).sum();
    table.class_arena.reserve(total_classes);
    table.source_class_ids.reserve(total_classes);
    let mut pending_scopes: Vec<(crate::span::FileId, ImportScope)> =
        Vec::with_capacity(unit_batches.len());
    let mut pkg_owner_cache: AHashMap<Symbol, Option<String>> = AHashMap::new();

    // Register all entered source classes, packages, source modules, and import scopes in deterministic unit order.
    for (unit_ref, (file_id, scope, classes, unit_diags)) in units.iter().zip(unit_batches) {
        let unit = unit_ref.borrow();
        diagnostics.extend(unit_diags);
        if let Some(pkg_decl) = &unit.package {
            let pkg_sym = Symbol::intern(&pkg_decl.name.to_internal());
            if !pkg_sym.is_empty() {
                if version >= crate::SourceVersion::Java9 {
                    let owner_opt = pkg_owner_cache
                        .entry(pkg_sym)
                        .or_insert_with(|| table.classpath.named_package_owner(pkg_sym.as_str()));
                    if let Some(owner) = owner_opt.as_deref() {
                        let req = table.file_modules.get(&file_id).map(String::as_str);
                        let exported = table.classpath.exported_to(owner, pkg_sym.as_str(), req)
                            || table
                                .source_modules
                                .get(owner)
                                .and_then(|m| m.exports.get(pkg_sym.as_str()))
                                .is_some_and(|to| {
                                    to.is_empty() || req.is_some_and(|r| to.iter().any(|x| x == r))
                                });
                        if req != Some(owner) && table.reads_module(req, owner) && exported {
                            diagnostics.push(Diagnostic::error(
                                DiagnosticCode::ACCESS,
                                pkg_decl.name.span,
                                format!("package exists in another module: {owner}"),
                            ));
                        }
                    }
                }
                table.source_packages.entry(pkg_sym).or_default();
            }
        }
        pending_scopes.push((file_id, scope));
        for mut cls in classes {
            cls.module_name = table.file_modules.get(&file_id).cloned();
            if cls.module_name.is_some() && cls.package.is_empty() {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::ACCESS,
                    cls.name_span,
                    "unnamed package is not allowed in named modules",
                ));
            }
            if let Some(m) = cls.module_name.as_ref()
                && table
                    .source_modules
                    .get(m)
                    .is_some_and(|module| !module.packages.contains(cls.package.as_str()))
                && let Some(module) = Arc::make_mut(&mut table.source_modules).get_mut(m)
            {
                module.packages.insert(cls.package.as_str().to_owned());
            }
            let name = cls.internal_name;
            if cls.simple_name == "<error>" {
                continue;
            }
            if let Some(prev) = table.get_source_class_sym(name)
                && prev.module_name == cls.module_name
            {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::DUPLICATE,
                    cls.name_span,
                    format!("duplicate class: {}", name.replace('/', ".")),
                )
                .with_help("rename one of the types or place it in a different package");
                if !prev.name_span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        prev.name_span,
                        format!("previous definition of `{}` here", cls.simple_name),
                    ));
                }
                diagnostics.push(diag);
                continue;
            }
            table
                .source_packages
                .entry(cls.package)
                .or_default()
                .push(name);
            let _ = table.insert_source_class(name, Arc::new(cls));
        }
    }

    // Precompute all source package prefixes (`"com"`, `"com/sun"`, `"com/sun/org"`, ...) for O(1) lookup.
    for pkg in table.source_packages.keys() {
        if pkg.is_empty() {
            continue;
        }
        table
            .source_package_prefixes
            .insert(pkg.as_str().to_string());
        let mut slice = pkg.as_str();
        while let Some((prefix, _)) = slice.rsplit_once('/') {
            if !table.source_package_prefixes.insert(prefix.to_string()) {
                break;
            }
            slice = prefix;
        }
    }

    // Refine single-type / static / on-demand imports for nested classes (e.g. `java/util/Map/Entry` -> `java/util/Map$Entry`)
    // in place across cores (`resolve_dotted_in_place` only queries `table.class_exists` and never touches `import_scopes`).
    // Reject unnamed-package types (`!internal.contains('/')`) in all non-module imports (JLS §7.5),
    // while retaining unresolved paths whose prefix is a named-package class so Sub-pass 2a can
    // refine inherited nested imports (e.g. `import p.Sub.Inherited.*;`).
    let refine_scope = |(_, scope): &mut (crate::span::FileId, ImportScope)| {
        let mut poisoned = Vec::new();
        scope.single_types.retain(|simple, raw_internal| {
            if !raw_internal.contains('/') {
                poisoned.push(simple.clone());
                return false;
            }
            if resolve_dotted_in_place(table, raw_internal) {
                if raw_internal.contains('/') {
                    return true;
                }
                poisoned.push(simple.clone());
                return false;
            }
            if !has_named_package_class_prefix(table, raw_internal) {
                poisoned.push(simple.clone());
            }
            true
        });
        for name in poisoned {
            scope.poisoned_imports.insert(name);
        }
        for pairs in scope.single_statics.values_mut() {
            pairs.retain_mut(|(owner, _)| {
                if !owner.contains('/') {
                    return false;
                }
                if resolve_dotted_in_place(table, owner) {
                    return owner.contains('/');
                }
                true
            });
        }
        scope.single_statics.retain(|_, pairs| !pairs.is_empty());
        scope.static_on_demand.retain_mut(|owner| {
            if !owner.contains('/') {
                return false;
            }
            if resolve_dotted_in_place(table, owner) {
                return owner.contains('/');
            }
            true
        });
        scope.on_demand_classes.retain_mut(|p| {
            if !p.contains('/') {
                return false;
            }
            if resolve_dotted_in_place(table, p) {
                return p.contains('/');
            }
            has_named_package_class_prefix(table, p)
        });
    };

    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;
        if pending_scopes.len() >= 8 {
            crate::driver::run_parallel(|| pending_scopes.par_iter_mut().for_each(refine_scope));
        } else {
            pending_scopes.iter_mut().for_each(refine_scope);
        }
    }
    #[cfg(target_family = "wasm")]
    pending_scopes.iter_mut().for_each(refine_scope);

    table.import_scopes.reserve(pending_scopes.len());
    table.import_scopes.extend(pending_scopes);
}

#[expect(
    clippy::too_many_lines,
    reason = "Builds a compilation unit's import scope and top-level/nested class shells"
)]
fn enter_unit_types(
    unit: &CompilationUnit,
    files: &[SourceFile],
    table: &SymbolTable,
) -> (
    crate::span::FileId,
    ImportScope,
    Vec<ClassSymbol>,
    Vec<Diagnostic>,
) {
    let mut unit_diags: Vec<Diagnostic> = Vec::new();
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());

    let is_compact = matches!(unit.kind, CompilationUnitKind::CompactSourceFile(_));
    let import_insert_pos = if let Some(last_imp) = unit.imports.last() {
        (last_imp.span.range.end, true)
    } else if let Some(pkg_decl) = &unit.package {
        (pkg_decl.span.range.end, true)
    } else {
        (0, false)
    };
    let mut scope = ImportScope {
        package: pkg.clone(),
        is_compact_source: is_compact,
        import_insert_pos,
        ..ImportScope::default()
    };

    for imp in &unit.imports {
        match imp.kind {
            ImportKind::SingleType => {
                let internal = imp.name.to_internal();
                if let Some(simple) = imp.name.parts.last() {
                    // Single-type conflict checks (including canonical equivalence for
                    // `import p.Base.Inner; import p.Sub.Inner;`) run in `validate_imports`
                    // once inherited nested types have been refined to canonical internal names.
                    scope
                        .single_types
                        .entry(simple.name.as_str().to_string())
                        .or_insert(internal);
                }
            }
            ImportKind::TypeOnDemand => {
                let prefix = imp.name.to_internal();
                scope.on_demand_packages.push(prefix.clone());
                scope.on_demand_classes.push(prefix);
            }
            ImportKind::SingleStatic => {
                if imp.name.parts.len() >= 2 {
                    let member = imp
                        .name
                        .parts
                        .last()
                        .map_or_else(String::new, |p| p.name.as_str().to_string());
                    let owner = imp
                        .name
                        .parts
                        .get(..imp.name.parts.len() - 1)
                        .unwrap_or(&[])
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join("/");
                    scope
                        .single_statics
                        .entry(member.clone())
                        .or_default()
                        .push((owner, member));
                }
            }
            ImportKind::StaticOnDemand => {
                scope.static_on_demand.push(imp.name.to_internal());
            }
            ImportKind::Module => {
                let mod_name = imp.name.to_dotted();
                let exported = table.imported_packages(unit.file_id, &mod_name);
                if exported.is_empty() && mod_name == "java.base" {
                    scope
                        .module_on_demand_packages
                        .push("java/lang".to_string());
                    scope
                        .module_on_demand_packages
                        .push("java/util".to_string());
                    scope.module_on_demand_packages.push("java/io".to_string());
                } else {
                    scope.module_on_demand_packages.extend(exported);
                }
            }
        }
    }

    // JEP 512: compact source files implicitly import `module java.base`!
    if is_compact {
        let exported = table.classpath.module_exported_packages("java.base");
        if exported.is_empty() {
            scope
                .module_on_demand_packages
                .push("java/lang".to_string());
            scope.module_on_demand_packages.push("java/io".to_string());
            scope
                .module_on_demand_packages
                .push("java/util".to_string());
        } else {
            scope.module_on_demand_packages.extend(exported);
        }
    }

    // `java.lang.*` is always implicitly imported.
    if !scope.on_demand_packages.iter().any(|p| p == "java/lang") {
        scope.on_demand_packages.push("java/lang".to_string());
    }

    let mut raw_classes: Vec<ClassSymbol> = Vec::new();
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            let source_file_name = find_file(files, unit.file_id)
                .and_then(|f| f.path().file_name())
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && !s.starts_with('<'));
            let mut enclosing_names = Vec::new();
            for decl in types {
                // JLS §7.6: a public top-level class/interface/enum/record/annotation `Foo` must
                // be declared in a source file named `Foo.java`.
                if let Some(actual_file_name) = source_file_name
                    && let Some((kind_label, mods, name_ident)) = match decl {
                        TypeDecl::Class(d) => Some(("class", &d.modifiers, &d.name)),
                        TypeDecl::Interface(d) => Some(("interface", &d.modifiers, &d.name)),
                        TypeDecl::Enum(d) => Some(("enum", &d.modifiers, &d.name)),
                        TypeDecl::Annotation(d) => Some(("@interface", &d.modifiers, &d.name)),
                        TypeDecl::Record(d) => Some(("record", &d.modifiers, &d.name)),
                        TypeDecl::Error(_) => None,
                    }
                    && mods.flags.contains(ModifierFlags::PUBLIC)
                    && name_ident.name != "<error>"
                {
                    let expected_name = format!("{}.java", name_ident.name);
                    if actual_file_name != expected_name {
                        unit_diags.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                name_ident.span,
                                format!(
                                    "{kind_label} {} is public, should be declared in a file named {expected_name}",
                                    name_ident.name
                                ),
                            )
                            .with_help(format!(
                                "rename the file to `{expected_name}` or remove the `public` modifier from `{}`",
                                name_ident.name
                            )),
                        );
                    }
                }
                enter_type_decl(
                    decl,
                    &unit.arena,
                    &pkg,
                    None,
                    false,
                    unit.file_id,
                    &mut enclosing_names,
                    &mut raw_classes,
                    &mut unit_diags,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let file = find_file(files, unit.file_id);
            let cname = file.map_or_else(|| "Main".to_string(), compact_class_name);
            let cname_sym = Symbol::intern(&cname);
            let mut cls = ClassSymbol {
                internal_name: cname_sym,
                simple_name: cname_sym,
                package: Symbol::EMPTY,
                enclosing_class: None,
                nest_host: cname_sym,
                kind: ClassKind::Class,
                access_flags: 0x0020 | 0x0010, // ACC_SUPER | ACC_FINAL (JEP 512 implicit class)
                source_modifiers: ModifierFlags::FINAL,
                is_source: true,
                file_id: unit.file_id,
                span: unit.span,
                name_span: unit.span,
                type_params: Vec::new(),
                super_class: Some(Type::object()),
                interfaces: Vec::new(),
                permitted_subclasses: Vec::new(),
                fields: Vec::new(),
                methods: Vec::new(),
                record_components: Vec::new(),
                nested_classes: AHashMap::new(),
                enum_constants: Vec::new(),
                enum_has_bodyless_constant: false,
                is_compact_source: true,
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
            let mut enclosing_names = vec![cname_sym];
            for m in members {
                if let MemberDecl::Type(nested) = m
                    && let Some(nested_name) = nested.name()
                {
                    let inner_internal = format!("{cname}${}", nested_name.name);
                    cls.nested_classes
                        .insert(nested_name.name, Symbol::intern(&inner_internal));
                    enter_type_decl(
                        nested,
                        &unit.arena,
                        "",
                        Some((&cname, cname_sym)),
                        false,
                        unit.file_id,
                        &mut enclosing_names,
                        &mut raw_classes,
                        &mut unit_diags,
                    );
                }
            }
            raw_classes.push(cls);
        }
        CompilationUnitKind::Modular(_) => {}
    }

    (unit.file_id, scope, raw_classes, unit_diags)
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Enters a class/interface/enum/record/annotation declaration and its nested types"
)]
fn enter_type_decl(
    decl: &TypeDecl,
    arena: &AstArena,
    pkg: &str,
    enclosing: Option<(&str, Symbol)>,
    enclosing_is_interface: bool,
    file_id: crate::span::FileId,
    enclosing_names: &mut Vec<Symbol>,
    out: &mut Vec<ClassSymbol>,
    unit_diags: &mut Vec<Diagnostic>,
) {
    let Some(name_ident) = decl.name() else {
        return;
    };
    let _ = arena;
    if enclosing.is_some()
        && name_ident.name != "<error>"
        && enclosing_names.contains(&name_ident.name)
    {
        unit_diags.push(
            Diagnostic::error(
                DiagnosticCode::DUPLICATE,
                name_ident.span,
                format!(
                    "class {} is already defined in {}",
                    name_ident.name,
                    enclosing.map_or("", |(e, _)| e).replace(['/', '$'], ".")
                ),
            )
            .with_help(format!(
                "rename nested type `{}` so it does not match any enclosing type name",
                name_ident.name
            )),
        );
    }
    let internal_name = if let Some((enc, _)) = enclosing {
        format!("{enc}${}", name_ident.name)
    } else if pkg.is_empty() {
        name_ident.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_ident.name)
    };

    let internal_sym = Symbol::intern(&internal_name);
    let nest_host = enclosing.map_or(internal_sym, |(_, host)| host);
    let (kind, mods, members) = match decl {
        TypeDecl::Class(d) => (ClassKind::Class, &d.modifiers, d.members.as_slice()),
        TypeDecl::Interface(d) => (ClassKind::Interface, &d.modifiers, d.members.as_slice()),
        TypeDecl::Enum(d) => (ClassKind::Enum, &d.modifiers, d.members.as_slice()),
        TypeDecl::Annotation(d) => (ClassKind::Annotation, &d.modifiers, d.members.as_slice()),
        TypeDecl::Record(d) => (ClassKind::Record, &d.modifiers, d.members.as_slice()),
        TypeDecl::Error(_) => return,
    };

    let mut source_modifiers = mods.flags;
    // Member types of interfaces/annotations are implicitly `public static` (JLS §9.5).
    if enclosing_is_interface {
        source_modifiers.insert(ModifierFlags::PUBLIC);
        source_modifiers.insert(ModifierFlags::STATIC);
    }
    // Nested interfaces, enums, records, and annotations are implicitly `static` (JLS §8.5.1, §8.9, §8.10).
    if enclosing.is_some()
        && matches!(
            kind,
            ClassKind::Interface | ClassKind::Enum | ClassKind::Record | ClassKind::Annotation
        )
    {
        source_modifiers.insert(ModifierFlags::STATIC);
    }

    let mut access = class_access_flags(source_modifiers, kind);
    // Enum with no constant class bodies is implicitly final unless abstract.
    if let TypeDecl::Enum(ed) = decl
        && !ed.constants.iter().any(|c| c.body.is_some())
        && !source_modifiers.contains(ModifierFlags::ABSTRACT)
    {
        access |= 0x0010; // ACC_FINAL
    }

    let self_is_iface = matches!(kind, ClassKind::Interface | ClassKind::Annotation);
    let mut nested_classes = AHashMap::new();
    enclosing_names.push(name_ident.name);
    for m in members {
        if let MemberDecl::Type(nested) = m
            && let Some(nn) = nested.name()
        {
            let inner_internal = format!("{internal_name}${}", nn.name);
            nested_classes.insert(nn.name, Symbol::intern(&inner_internal));
            enter_type_decl(
                nested,
                arena,
                pkg,
                Some((&internal_name, nest_host)),
                self_is_iface,
                file_id,
                enclosing_names,
                out,
                unit_diags,
            );
        }
    }
    enclosing_names.pop();

    let cls = ClassSymbol {
        internal_name: internal_sym,
        simple_name: name_ident.name,
        package: Symbol::intern(pkg),
        enclosing_class: enclosing.map(|(parent, _)| Symbol::intern(parent)),
        nest_host,
        kind,
        access_flags: access,
        source_modifiers,
        is_source: true,
        file_id,
        span: decl.span(),
        name_span: name_ident.span,
        type_params: Vec::new(),
        super_class: None,
        interfaces: Vec::new(),
        permitted_subclasses: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        record_components: Vec::new(),
        nested_classes,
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
    out.push(cls);
}

/// Phase 2: Resolve type headers (type params, supertypes, interfaces, permits, fields, methods, constructors).
pub fn resolve_headers<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    // Sub-pass 2a: resolve type parameters and superclass/interface hierarchy using a parallel
    // dirty-set fixed point with zero `ClassSymbol` clones.
    resolve_hierarchy_headers_fixed_point(units, files, table, diagnostics);

    // JLS §8.1.6 / §9.1.4: sealed classes/interfaces without an explicit `permits` clause
    // implicitly permit all top-level and nested subtypes declared in the same compilation unit.
    populate_implicit_sealed_permits(table);

    // Sub-pass 2b: resolve all member headers in parallel across compilation units.
    let resolve_unit_members = |unit_ref: &U| -> (Vec<ClassSymbol>, DiagnosticBag) {
        let unit = unit_ref.borrow();
        let mut local_classes: Vec<ClassSymbol> = Vec::new();
        let mut bag = DiagnosticBag::new();
        let pkg = unit
            .package
            .as_ref()
            .map_or_else(String::new, |p| p.name.to_internal());
        match &unit.kind {
            CompilationUnitKind::Ordinary(types) => {
                for decl in types {
                    resolve_type_members(
                        decl,
                        &unit.arena,
                        &pkg,
                        None,
                        unit.file_id,
                        table,
                        &mut local_classes,
                        &mut bag,
                    );
                }
            }
            CompilationUnitKind::CompactSourceFile(members) => {
                let file = find_file(files, unit.file_id);
                let cname = file.map_or_else(|| "Main".to_string(), compact_class_name);
                if let Some(arc) = table.get_source_class(&cname) {
                    let mut cls = (**arc).clone();
                    let tv_scope = AHashMap::new();
                    populate_members(
                        &mut cls,
                        members,
                        &unit.arena,
                        unit.file_id,
                        &tv_scope,
                        table,
                        &mut bag,
                    );
                    ensure_default_constructor(&mut cls);
                    local_classes.push(cls);
                }
                for m in members {
                    if let MemberDecl::Type(nested) = m {
                        resolve_type_members(
                            nested,
                            &unit.arena,
                            "",
                            Some(&cname),
                            unit.file_id,
                            table,
                            &mut local_classes,
                            &mut bag,
                        );
                    }
                }
            }
            CompilationUnitKind::Modular(_) => {}
        }
        (local_classes, bag)
    };

    #[cfg(not(target_family = "wasm"))]
    let member_batches: Vec<(Vec<ClassSymbol>, DiagnosticBag)> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| units.par_iter().map(resolve_unit_members).collect())
        } else {
            units.iter().map(resolve_unit_members).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let member_batches: Vec<(Vec<ClassSymbol>, DiagnosticBag)> =
        units.iter().map(resolve_unit_members).collect();

    for (batch, bag) in member_batches {
        for cls in batch {
            let _ = table.insert_source_class(cls.internal_name, Arc::new(cls));
        }
        diagnostics.extend(bag.into_vec());
    }
    // Sub-pass 2b-bis: discover and enter anonymous classes, local classes, and enum constant bodies.
    let constant_scopes = enter_local_and_anon_classes(units, files, table, diagnostics);

    // Precompute nest_members (`NestHost -> [Host$Inner, Host$1, ...]`) once in O(N) for codegen.
    for cls in &table.class_arena {
        let name = cls.internal_name.as_str();
        if cls.enclosing_class.is_some() {
            let host = cls.nest_host_name();
            table
                .nest_members
                .entry(host.to_string())
                .or_default()
                .push(name.to_string());
        }
    }

    // Sub-pass 2b-const: evaluate compile-time constant `final` fields referencing other constant fields
    // (e.g. `static final short DV_ID = DV_NOTATION + 1;`).
    resolve_constant_fields(units, files, table, &constant_scopes);

    // Sub-pass 2c: cycle detection on source class hierarchy.
    detect_inheritance_cycles(table, diagnostics);
}

/// Resolved header fields produced by Sub-pass 2a for a single source class, applied in place
/// onto the existing `ClassSymbol` without cloning the rest of the symbol.
struct HeaderUpdate {
    internal_name: Symbol,
    type_params: Vec<TypeParamSymbol>,
    super_class: Option<Type>,
    interfaces: Vec<Type>,
    permitted_subclasses: Vec<String>,
}

fn resolve_unit_hierarchy_headers(
    unit: &CompilationUnit,
    files: &[SourceFile],
    table: &SymbolTable,
) -> (Vec<HeaderUpdate>, DiagnosticBag) {
    let mut updates = Vec::new();
    let mut bag = DiagnosticBag::new();
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                resolve_type_hierarchy_header(
                    decl,
                    &pkg,
                    None,
                    unit.file_id,
                    table,
                    &mut updates,
                    &mut bag,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let file = find_file(files, unit.file_id);
            let cname = file.map_or_else(|| "Main".to_string(), compact_class_name);
            for m in members {
                if let MemberDecl::Type(nested) = m {
                    resolve_type_hierarchy_header(
                        nested,
                        "",
                        Some(&cname),
                        unit.file_id,
                        table,
                        &mut updates,
                        &mut bag,
                    );
                }
            }
        }
        CompilationUnitKind::Modular(_) => {}
    }
    (updates, bag)
}

fn run_header_pass_refs(
    batch: &[&CompilationUnit],
    files: &[SourceFile],
    table: &SymbolTable,
) -> Vec<(Vec<HeaderUpdate>, DiagnosticBag)> {
    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;
        if batch.len() >= 8 {
            return crate::driver::run_parallel(|| {
                batch
                    .par_iter()
                    .map(|u| resolve_unit_hierarchy_headers(u, files, table))
                    .collect()
            });
        }
    }
    batch
        .iter()
        .map(|u| resolve_unit_hierarchy_headers(u, files, table))
        .collect()
}

#[expect(
    clippy::too_many_lines,
    reason = "Fixed-point hierarchy header resolution with parallel Pass 0, inherited import refinement, and dirty-unit narrowing"
)]
fn resolve_hierarchy_headers_fixed_point<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    // Pass 0: resolve every compilation unit in parallel against Phase 1 class shells.
    #[cfg(not(target_family = "wasm"))]
    let pass0: Vec<(Vec<HeaderUpdate>, DiagnosticBag)> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| {
                units
                    .par_iter()
                    .map(|u| resolve_unit_hierarchy_headers(u.borrow(), files, table))
                    .collect()
            })
        } else {
            units
                .iter()
                .map(|u| resolve_unit_hierarchy_headers(u.borrow(), files, table))
                .collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let pass0: Vec<(Vec<HeaderUpdate>, DiagnosticBag)> = units
        .iter()
        .map(|u| resolve_unit_hierarchy_headers(u.borrow(), files, table))
        .collect();

    let mut pass0_meta: Vec<(bool, smallvec::SmallVec<Symbol, 4>)> =
        Vec::with_capacity(pass0.len());
    for (updates, bag) in pass0 {
        let had_diags = !bag.items().is_empty();
        let mut syms: smallvec::SmallVec<Symbol, 4> = smallvec::SmallVec::new();
        for upd in updates {
            syms.push(upd.internal_name);
            let _ = apply_header_update(table, upd);
        }
        pass0_meta.push((had_diags, syms));
    }

    // Refine inherited single-type / static / on-demand class imports now that Pass 0 populated supertypes.
    let imports_refined = refine_inherited_imports(table);

    // Identify the exact sound subset of units whose resolved headers or diagnostics could change
    // now that all classes' type parameters and supertypes are populated in `table`.
    let mut active_units: Vec<(&CompilationUnit, smallvec::SmallVec<Symbol, 4>)> = units
        .iter()
        .zip(pass0_meta)
        .filter_map(|(unit_ref, (had_diags, syms))| {
            let unit = unit_ref.borrow();
            (had_diags
                || imports_refined
                || unit_may_depend_on_hierarchy(unit, table)
                || syms.iter().any(|&s| class_header_has_stale_raw(table, s)))
            .then_some((unit, syms))
        })
        .collect();

    if active_units.is_empty() {
        return;
    }

    // Each snapshot can expose another inherited member type, even within one
    // unit. Bound retries cleanly and narrow active units to changed/dependent units.
    let max_depth = table.class_arena.len().min(64);
    for depth in 0..=max_depth {
        let batch_refs: Vec<&CompilationUnit> = active_units.iter().map(|(u, _)| *u).collect();
        let pass = run_header_pass_refs(&batch_refs, files, table);
        let mut changed_syms: AHashSet<Symbol> = AHashSet::new();
        let mut unit_meta: Vec<(bool, bool)> = Vec::with_capacity(pass.len());
        let mut bags = Vec::with_capacity(pass.len());
        for (updates, bag) in pass {
            let had_diags = !bag.items().is_empty();
            let mut unit_changed = false;
            for upd in updates {
                let sym = upd.internal_name;
                if apply_header_update(table, upd) {
                    unit_changed = true;
                    changed_syms.insert(sym);
                }
            }
            unit_meta.push((unit_changed, had_diags));
            bags.push(bag);
        }
        let refined_more = if changed_syms.is_empty() {
            false
        } else {
            refine_inherited_imports(table)
        };
        if (changed_syms.is_empty() && !refined_more) || depth == max_depth {
            for bag in bags {
                diagnostics.extend(bag.into_vec());
            }
            break;
        }
        if !refined_more {
            let mut next_active = Vec::with_capacity(active_units.len());
            for ((unit, syms), (unit_changed, had_diags)) in active_units.into_iter().zip(unit_meta)
            {
                if unit_changed
                    || had_diags
                    || syms.iter().any(|&s| {
                        class_header_has_stale_raw(table, s)
                            || class_header_depends_on_changed(table, s, &changed_syms)
                    })
                    || unit_imports_depend_on_changed(unit.file_id, table, &changed_syms)
                {
                    next_active.push((unit, syms));
                }
            }
            active_units = next_active;
            if active_units.is_empty() {
                break;
            }
        }
    }
}

fn refine_inherited_imports(table: &mut SymbolTable) -> bool {
    let mut single_updates: Vec<(crate::span::FileId, String, String)> = Vec::new();
    let mut static_updates: Vec<(crate::span::FileId, String, usize, String)> = Vec::new();
    let mut static_od_updates: Vec<(crate::span::FileId, usize, String)> = Vec::new();
    let mut class_od_updates: Vec<(crate::span::FileId, usize, String)> = Vec::new();

    for (&fid, scope) in &table.import_scopes {
        for (simple, raw) in &scope.single_types {
            if !table.class_exists(raw)
                && let Some(resolved) = resolve_import_type_path(table, raw)
                && resolved.contains('/')
                && resolved != *raw
            {
                single_updates.push((fid, simple.clone(), resolved));
            }
        }
        for (member, pairs) in &scope.single_statics {
            for (idx, (owner, _)) in pairs.iter().enumerate() {
                if !table.class_exists(owner)
                    && let Some(resolved) = resolve_import_type_path(table, owner)
                    && resolved.contains('/')
                    && resolved != *owner
                {
                    static_updates.push((fid, member.clone(), idx, resolved));
                }
            }
        }
        for (idx, owner) in scope.static_on_demand.iter().enumerate() {
            if !table.class_exists(owner)
                && let Some(resolved) = resolve_import_type_path(table, owner)
                && resolved.contains('/')
                && resolved != *owner
            {
                static_od_updates.push((fid, idx, resolved));
            }
        }
        for (idx, owner) in scope.on_demand_classes.iter().enumerate() {
            if !table.class_exists(owner)
                && let Some(resolved) = resolve_import_type_path(table, owner)
                && resolved.contains('/')
                && resolved != *owner
            {
                class_od_updates.push((fid, idx, resolved));
            }
        }
    }

    let changed = !single_updates.is_empty()
        || !static_updates.is_empty()
        || !static_od_updates.is_empty()
        || !class_od_updates.is_empty();
    for (fid, simple, resolved) in single_updates {
        if let Some(sc) = table.import_scopes.get_mut(&fid) {
            sc.single_types.insert(simple, resolved);
        }
    }
    for (fid, member, idx, resolved) in static_updates {
        if let Some(sc) = table.import_scopes.get_mut(&fid)
            && let Some(pairs) = sc.single_statics.get_mut(&member)
            && let Some((owner, _)) = pairs.get_mut(idx)
        {
            *owner = resolved;
        }
    }
    for (fid, idx, resolved) in static_od_updates {
        if let Some(sc) = table.import_scopes.get_mut(&fid)
            && let Some(slot) = sc.static_on_demand.get_mut(idx)
        {
            *slot = resolved;
        }
    }
    for (fid, idx, resolved) in class_od_updates {
        if let Some(sc) = table.import_scopes.get_mut(&fid)
            && let Some(slot) = sc.on_demand_classes.get_mut(idx)
        {
            *slot = resolved;
        }
    }
    changed
}

fn sym_reaches_changed(table: &SymbolTable, start: Symbol, changed: &AHashSet<Symbol>) -> bool {
    if changed.contains(&start) {
        return true;
    }
    let mut visited: smallvec::SmallVec<Symbol, 8> = smallvec::SmallVec::new();
    let mut stack: smallvec::SmallVec<Symbol, 8> = smallvec::SmallVec::new();
    stack.push(start);
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        if steps >= 32 || visited.contains(&cur) {
            continue;
        }
        steps += 1;
        visited.push(cur);
        if changed.contains(&cur) {
            return true;
        }
        if let Some(cls) = table.get_class_sym(cur) {
            if let Some(sc) = cls.super_class.as_ref() {
                let s = sc.internal_symbol();
                if s != Symbol::OBJECT {
                    stack.push(s);
                }
            }
            for iface in &cls.interfaces {
                stack.push(iface.internal_symbol());
            }
            if let Some(enc) = cls.enclosing_class {
                stack.push(enc);
            }
        }
    }
    false
}

fn type_depends_on_changed(table: &SymbolTable, ty: &Type, changed: &AHashSet<Symbol>) -> bool {
    match ty {
        Type::Class(ct) => {
            sym_reaches_changed(table, ct.internal_name, changed)
                || ct.owner.as_deref().is_some_and(|o| {
                    type_depends_on_changed(table, &Type::Class(o.clone()), changed)
                })
                || ct.args.iter().any(|arg| match arg {
                    TypeArg::Exact(t) => type_depends_on_changed(table, t, changed),
                    TypeArg::Wildcard { upper, lower } => {
                        upper
                            .as_deref()
                            .is_some_and(|u| type_depends_on_changed(table, u, changed))
                            || lower
                                .as_deref()
                                .is_some_and(|l| type_depends_on_changed(table, l, changed))
                    }
                })
        }
        Type::Array(elem) => type_depends_on_changed(table, elem, changed),
        Type::Intersection(parts) => parts
            .iter()
            .any(|p| type_depends_on_changed(table, p, changed)),
        Type::TypeVar(tv) => changed.contains(&tv.owner),
        _ => false,
    }
}

fn class_header_depends_on_changed(
    table: &SymbolTable,
    sym: Symbol,
    changed: &AHashSet<Symbol>,
) -> bool {
    let Some(cls) = table.get_source_class_sym(sym) else {
        return false;
    };
    if cls
        .enclosing_class
        .is_some_and(|enc| sym_reaches_changed(table, enc, changed))
    {
        return true;
    }
    if cls
        .super_class
        .as_ref()
        .is_some_and(|sc| type_depends_on_changed(table, sc, changed))
    {
        return true;
    }
    if cls
        .interfaces
        .iter()
        .any(|i| type_depends_on_changed(table, i, changed))
    {
        return true;
    }
    cls.type_params.iter().any(|tp| {
        tp.bounds
            .iter()
            .any(|b| type_depends_on_changed(table, b, changed))
    })
}

fn unit_imports_depend_on_changed(
    file_id: crate::span::FileId,
    table: &SymbolTable,
    changed: &AHashSet<Symbol>,
) -> bool {
    let Some(scope) = table.import_scopes.get(&file_id) else {
        return false;
    };
    let check_name = |name: &str| {
        Symbol::lookup(name).is_some_and(|s| sym_reaches_changed(table, s, changed))
            || !table.class_exists(name)
    };
    scope.on_demand_classes.iter().any(|o| check_name(o))
        || scope.static_on_demand.iter().any(|o| check_name(o))
        || scope
            .single_statics
            .values()
            .any(|pairs| pairs.iter().any(|(o, _)| check_name(o)))
        || scope.single_types.values().any(|t| !table.class_exists(t))
}

fn apply_header_update(table: &mut SymbolTable, upd: HeaderUpdate) -> bool {
    let Some(arc) = table.get_source_class_mut_sym(upd.internal_name) else {
        return false;
    };
    let cls = Arc::make_mut(arc);
    let mut visited = smallvec::SmallVec::<(Symbol, Symbol), 8>::new();
    let changed = !type_params_exact_eq(&cls.type_params, &upd.type_params, &mut visited)
        || !opt_type_exact_eq(
            cls.super_class.as_ref(),
            upd.super_class.as_ref(),
            &mut visited,
        )
        || !type_slice_exact_eq(&cls.interfaces, &upd.interfaces, &mut visited)
        || cls.permitted_subclasses != upd.permitted_subclasses;
    cls.type_params = upd.type_params;
    cls.super_class = upd.super_class;
    cls.interfaces = upd.interfaces;
    cls.permitted_subclasses = upd.permitted_subclasses;
    changed
}

fn opt_type_exact_eq(
    a: Option<&Type>,
    b: Option<&Type>,
    visited: &mut smallvec::SmallVec<(Symbol, Symbol), 8>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => types_exact_eq(x, y, visited),
        _ => false,
    }
}

fn type_slice_exact_eq(
    a: &[Type],
    b: &[Type],
    visited: &mut smallvec::SmallVec<(Symbol, Symbol), 8>,
) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| types_exact_eq(x, y, visited))
}

fn type_params_exact_eq(
    a: &[TypeParamSymbol],
    b: &[TypeParamSymbol],
    visited: &mut smallvec::SmallVec<(Symbol, Symbol), 8>,
) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.name == y.name && type_slice_exact_eq(&x.bounds, &y.bounds, visited))
}

fn types_exact_eq(
    a: &Type,
    b: &Type,
    visited: &mut smallvec::SmallVec<(Symbol, Symbol), 8>,
) -> bool {
    match (a, b) {
        (Type::Class(ca), Type::Class(cb)) => class_type_exact_eq(ca, cb, visited),
        (Type::Array(ea), Type::Array(eb)) => {
            Arc::ptr_eq(ea, eb) || types_exact_eq(ea, eb, visited)
        }
        (Type::TypeVar(va), Type::TypeVar(vb)) => {
            if va.name != vb.name || va.owner != vb.owner {
                return false;
            }
            if Arc::ptr_eq(&va.upper_bound, &vb.upper_bound) {
                return true;
            }
            let key = (va.owner, va.name);
            if visited.contains(&key) {
                return true;
            }
            visited.push(key);
            types_exact_eq(&va.upper_bound, &vb.upper_bound, visited)
        }
        (Type::Intersection(ia), Type::Intersection(ib)) => {
            Arc::ptr_eq(ia, ib) || type_slice_exact_eq(ia, ib, visited)
        }
        _ => a == b,
    }
}

fn class_type_exact_eq(
    a: &ClassType,
    b: &ClassType,
    visited: &mut smallvec::SmallVec<(Symbol, Symbol), 8>,
) -> bool {
    if a.internal_name != b.internal_name || a.is_raw != b.is_raw || a.args.len() != b.args.len() {
        return false;
    }
    let owners_eq = match (&a.owner, &b.owner) {
        (None, None) => true,
        (Some(oa), Some(ob)) => Arc::ptr_eq(oa, ob) || class_type_exact_eq(oa, ob, visited),
        _ => false,
    };
    if !owners_eq {
        return false;
    }
    a.args
        .iter()
        .zip(b.args.iter())
        .all(|(xa, xb)| match (xa, xb) {
            (TypeArg::Exact(ta), TypeArg::Exact(tb)) => types_exact_eq(ta, tb, visited),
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
                let u_eq = match (ua, ub) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || types_exact_eq(x, y, visited),
                    _ => false,
                };
                let l_eq = match (la, lb) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || types_exact_eq(x, y, visited),
                    _ => false,
                };
                u_eq && l_eq
            }
            _ => false,
        })
}

fn unit_may_depend_on_hierarchy(unit: &CompilationUnit, table: &SymbolTable) -> bool {
    if let Some(scope) = table.import_scopes.get(&unit.file_id)
        && (!scope.single_statics.is_empty()
            || !scope.static_on_demand.is_empty()
            || !scope.on_demand_classes.is_empty()
            || scope.single_types.values().any(|t| !table.class_exists(t)))
    {
        return true;
    }
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => types.iter().any(decl_may_depend_on_hierarchy),
        CompilationUnitKind::CompactSourceFile(members) => {
            members.iter().any(|m| matches!(m, MemberDecl::Type(_)))
        }
        CompilationUnitKind::Modular(_) => false,
    }
}

fn decl_may_depend_on_hierarchy(decl: &TypeDecl) -> bool {
    match decl {
        TypeDecl::Class(d) => {
            d.members.iter().any(|m| matches!(m, MemberDecl::Type(_)))
                || !d.permits.is_empty()
                || d.type_params.iter().any(|tp| !tp.bounds.is_empty())
                || d.extends.as_ref().is_some_and(type_ref_has_qualified_name)
                || d.implements.iter().any(type_ref_has_qualified_name)
        }
        TypeDecl::Interface(d) => {
            d.members.iter().any(|m| matches!(m, MemberDecl::Type(_)))
                || !d.permits.is_empty()
                || d.type_params.iter().any(|tp| !tp.bounds.is_empty())
                || d.extends.iter().any(type_ref_has_qualified_name)
        }
        TypeDecl::Enum(d) => {
            d.members.iter().any(|m| matches!(m, MemberDecl::Type(_)))
                || d.implements.iter().any(type_ref_has_qualified_name)
        }
        TypeDecl::Annotation(d) => d.members.iter().any(|m| matches!(m, MemberDecl::Type(_))),
        TypeDecl::Record(d) => {
            d.members.iter().any(|m| matches!(m, MemberDecl::Type(_)))
                || d.type_params.iter().any(|tp| !tp.bounds.is_empty())
                || d.implements.iter().any(type_ref_has_qualified_name)
        }
        TypeDecl::Error(_) => false,
    }
}

fn type_ref_has_qualified_name(tr: &TypeRef) -> bool {
    match tr {
        TypeRef::Named { segments, .. } => {
            if segments.len() >= 2 {
                return true;
            }
            segments.iter().any(|s| {
                s.type_args
                    .as_ref()
                    .is_some_and(|args| args.iter().any(type_ref_has_qualified_name))
            })
        }
        TypeRef::Array { element, .. } => type_ref_has_qualified_name(element),
        TypeRef::Wildcard { bound, .. } => match bound {
            None => false,
            Some(WildcardBound::Extends(t) | WildcardBound::Super(t)) => {
                type_ref_has_qualified_name(t)
            }
        },
        TypeRef::Intersection(ts, _) | TypeRef::Union(ts, _) => {
            ts.iter().any(type_ref_has_qualified_name)
        }
        TypeRef::Primitive { .. } | TypeRef::Void(_) | TypeRef::Var(_) | TypeRef::Error(_) => false,
    }
}

fn class_header_has_stale_raw(table: &SymbolTable, sym: Symbol) -> bool {
    let Some(cls) = table.get_source_class_sym(sym) else {
        return false;
    };
    if cls
        .super_class
        .as_ref()
        .is_some_and(|t| type_has_stale_raw(t, table))
    {
        return true;
    }
    if cls.interfaces.iter().any(|t| type_has_stale_raw(t, table)) {
        return true;
    }
    cls.type_params
        .iter()
        .any(|tp| tp.bounds.iter().any(|t| type_has_stale_raw(t, table)))
}

fn type_has_stale_raw(ty: &Type, table: &SymbolTable) -> bool {
    match ty {
        Type::Class(ct) => {
            if ct.args.is_empty()
                && !ct.is_raw
                && table
                    .get_class_sym(ct.internal_name)
                    .is_some_and(|c| !c.type_params.is_empty())
            {
                return true;
            }
            if ct
                .owner
                .as_ref()
                .is_some_and(|o| type_has_stale_raw(&Type::Class((**o).clone()), table))
            {
                return true;
            }
            ct.args.iter().any(|arg| match arg {
                TypeArg::Exact(t) => type_has_stale_raw(t, table),
                TypeArg::Wildcard { upper, lower } => {
                    upper.as_ref().is_some_and(|t| type_has_stale_raw(t, table))
                        || lower.as_ref().is_some_and(|t| type_has_stale_raw(t, table))
                }
            })
        }
        Type::Array(elem) => type_has_stale_raw(elem, table),
        Type::Intersection(bounds) => bounds.iter().any(|b| type_has_stale_raw(b, table)),
        _ => false,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Resolves extends/implements/permits headers across all five Java type declaration kinds"
)]
fn resolve_type_hierarchy_header(
    decl: &TypeDecl,
    pkg: &str,
    enclosing: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    out: &mut Vec<HeaderUpdate>,
    diagnostics: &mut DiagnosticBag,
) {
    let Some(name_ident) = decl.name() else {
        return;
    };
    let internal_name = if let Some(enc) = enclosing {
        format!("{enc}${}", name_ident.name)
    } else if pkg.is_empty() {
        name_ident.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_ident.name)
    };

    let Some(cls) = table.get_source_class(&internal_name) else {
        return;
    };

    // Collect enclosing class type variables if non-static inner class.
    let mut tv_scope = collect_enclosing_type_vars(table, cls);
    // JLS §6.5.5.2: `extends` and `implements` clauses are resolved in the enclosing scope of `cls`,
    // NOT inside `cls`'s own inherited hierarchy (prevents a superinterface's nested type from
    // shadowing a sibling type declared in the enclosing class!), while access checking still uses
    // `cls`'s own nest (`&internal_name`) so `class Node implements Comparable<Node.Key> { private static class Key {} }` succeeds.
    let header_scope = enclosing.unwrap_or("");
    let resolve_header_ref =
        |tr: &TypeRef, tv_scope: &AHashMap<Symbol, Type>, diagnostics: &mut DiagnosticBag| {
            resolve_type_ref_full(
                tr,
                header_scope,
                Some(&internal_name),
                None,
                file_id,
                tv_scope,
                table,
                None,
                &[],
                diagnostics,
                TypeUseSink::Table,
            )
        };

    let mut type_params = Vec::new();
    let mut super_class = None;
    let mut interfaces = Vec::new();
    let mut permitted_subclasses = Vec::new();

    match decl {
        TypeDecl::Class(d) => {
            type_params = resolve_type_params(
                &d.type_params,
                &internal_name,
                file_id,
                &mut tv_scope,
                table,
                diagnostics,
            );
            super_class = if internal_name == "java/lang/Object" {
                None
            } else if let Some(ext) = d.extends.as_ref() {
                Some(resolve_header_ref(ext, &tv_scope, diagnostics))
            } else {
                Some(Type::object())
            };
            interfaces = d
                .implements
                .iter()
                .map(|i| resolve_header_ref(i, &tv_scope, diagnostics))
                .collect();
            permitted_subclasses = d
                .permits
                .iter()
                .map(|p| {
                    resolve_type_ref(p, &internal_name, file_id, &tv_scope, table, diagnostics)
                        .internal_name()
                })
                .collect();
        }
        TypeDecl::Interface(d) => {
            type_params = resolve_type_params(
                &d.type_params,
                &internal_name,
                file_id,
                &mut tv_scope,
                table,
                diagnostics,
            );
            super_class = Some(Type::object());
            interfaces = d
                .extends
                .iter()
                .map(|i| resolve_header_ref(i, &tv_scope, diagnostics))
                .collect();
            permitted_subclasses = d
                .permits
                .iter()
                .map(|p| {
                    resolve_type_ref(p, &internal_name, file_id, &tv_scope, table, diagnostics)
                        .internal_name()
                })
                .collect();
        }
        TypeDecl::Enum(d) => {
            super_class = Some(Type::Class(ClassType::parameterized(
                "java/lang/Enum",
                vec![TypeArg::Exact(Type::class_sym(cls.internal_name))],
            )));
            interfaces = d
                .implements
                .iter()
                .map(|i| resolve_header_ref(i, &tv_scope, diagnostics))
                .collect();
        }
        TypeDecl::Annotation(_) => {
            super_class = Some(Type::object());
            interfaces = vec![Type::class("java/lang/annotation/Annotation")];
        }
        TypeDecl::Record(d) => {
            type_params = resolve_type_params(
                &d.type_params,
                &internal_name,
                file_id,
                &mut tv_scope,
                table,
                diagnostics,
            );
            super_class = Some(Type::class("java/lang/Record"));
            interfaces = d
                .implements
                .iter()
                .map(|i| resolve_header_ref(i, &tv_scope, diagnostics))
                .collect();
        }
        TypeDecl::Error(_) => {}
    }

    out.push(HeaderUpdate {
        internal_name: cls.internal_name,
        type_params,
        super_class,
        interfaces,
        permitted_subclasses,
    });

    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => &[],
    };
    for m in members {
        if let MemberDecl::Type(nested) = m {
            resolve_type_hierarchy_header(
                nested,
                pkg,
                Some(&internal_name),
                file_id,
                table,
                out,
                diagnostics,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Populates explicit and synthesized members (enum values/valueOf, record accessors/canonical ctor/equals/hashCode/toString)"
)]
fn resolve_type_members(
    decl: &TypeDecl,
    arena: &AstArena,
    pkg: &str,
    enclosing: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    out: &mut Vec<ClassSymbol>,
    diagnostics: &mut DiagnosticBag,
) {
    let Some(name_ident) = decl.name() else {
        return;
    };
    let internal_name = if let Some(enc) = enclosing {
        format!("{enc}${}", name_ident.name)
    } else if pkg.is_empty() {
        name_ident.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_ident.name)
    };

    let Some(arc) = table.get_source_class(&internal_name) else {
        return;
    };
    let mut cls = (**arc).clone();

    let internal_sym = cls.internal_name;
    let mut tv_scope = collect_enclosing_type_vars(table, &cls);
    for tp in &cls.type_params {
        tv_scope.insert(
            tp.name,
            Type::TypeVar(TypeVar {
                name: tp.name,
                owner: internal_sym,
                lower_bound: None,
                upper_bound: Arc::new(tp.upper_bound()),
                capture_id: 0,
            }),
        );
    }

    if let Some(mods) = decl.modifiers() {
        for meta in &mods.annotations {
            let parts: smallvec::SmallVec<&str, 4> =
                meta.name.parts.iter().map(|p| p.name.as_str()).collect();
            let ty = resolve_type_name(&parts, &internal_name, file_id, table);
            match ty.as_deref() {
                Some("java/lang/Deprecated") => {
                    cls.deprecated = true;
                }
                Some("java/lang/FunctionalInterface") => {
                    cls.has_functional_interface_annotation = true;
                }
                Some("java/lang/annotation/Documented") if cls.kind == ClassKind::Annotation => {
                    cls.documented = true;
                }
                Some("java/lang/annotation/Inherited") if cls.kind == ClassKind::Annotation => {
                    cls.inherited = true;
                }
                Some("java/lang/annotation/Retention") if cls.kind == ClassKind::Annotation => {
                    if let Some(arg) = meta.args.first()
                        && let crate::ast::AnnotationValue::Expr(e) = &arg.value
                    {
                        cls.retention = arena
                            .annotation_enum_name(*e)
                            .map(|name| name.as_str().to_string());
                    }
                }
                Some("java/lang/annotation/Repeatable") if cls.kind == ClassKind::Annotation => {
                    if let Some(arg) = meta.args.first()
                        && let crate::ast::AnnotationValue::Expr(e) = &arg.value
                        && let ExprKind::ClassLiteral(t) = &arena.expr(*e).kind
                    {
                        let container = resolve_type_ref(
                            t,
                            &internal_name,
                            file_id,
                            &tv_scope,
                            table,
                            diagnostics,
                        );
                        cls.repeatable_container = Some(container.internal_name());
                    }
                }
                Some("java/lang/annotation/Target") if cls.kind == ClassKind::Annotation => {
                    if let Some(arg) = meta.args.first() {
                        let values = match &arg.value {
                            crate::ast::AnnotationValue::Array(v, _) => v.as_slice(),
                            other => std::slice::from_ref(other),
                        };
                        cls.annotation_targets = Some(
                            values
                                .iter()
                                .filter_map(|v| {
                                    let crate::ast::AnnotationValue::Expr(e) = v else {
                                        return None;
                                    };
                                    arena
                                        .annotation_enum_name(*e)
                                        .map(|name| name.as_str().to_string())
                                })
                                .collect(),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    match decl {
        TypeDecl::Class(ClassDecl { members, .. }) => {
            populate_members(
                &mut cls,
                members,
                arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );
            ensure_default_constructor(&mut cls);
        }
        TypeDecl::Interface(InterfaceDecl { members, .. }) => {
            populate_members(
                &mut cls,
                members,
                arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );
        }
        TypeDecl::Annotation(d) => {
            populate_members(
                &mut cls,
                &d.members,
                arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );
        }
        TypeDecl::Enum(EnumDecl {
            constants, members, ..
        }) => {
            let self_ty = Type::class_sym(internal_sym);
            let mut seen_consts: AHashMap<Symbol, crate::span::Span> = AHashMap::new();
            for c in constants {
                if c.body.is_none() {
                    cls.enum_has_bodyless_constant = true;
                }
                let cname_sym = c.name.name;
                if c.name.name != "<error>"
                    && let Some(prev_span) = seen_consts.insert(cname_sym, c.name.span)
                {
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::DUPLICATE,
                        c.name.span,
                        format!(
                            "variable {} is already defined in enum {}",
                            c.name.name, cls.simple_name
                        ),
                    )
                    .with_help("rename or remove the duplicate enum constant");
                    if !prev_span.file.is_synthetic() {
                        diag = diag.with_label(Label::secondary(
                            prev_span,
                            format!("previous enum constant `{}` here", c.name.name),
                        ));
                    }
                    diagnostics.push(diag);
                }
                let deprecated = has_resolved_annotation(
                    &c.annotations,
                    "Deprecated",
                    "java/lang/Deprecated",
                    &internal_name,
                    file_id,
                    table,
                );
                cls.enum_constants.push(c.name.name.as_str().to_string());
                cls.fields.push(FieldSymbol {
                    owner: internal_sym,
                    name: cname_sym,
                    ty: self_ty.clone(),
                    access_flags: 0x0001 | 0x0008 | 0x0010 | 0x4000, // PUBLIC STATIC FINAL ENUM
                    const_value: None,
                    deprecated,
                    has_initializer: true,
                    has_native_annotation: false,
                    span: c.name.span,
                });
            }
            // Synthesize `public static E[] values()` and `public static E valueOf(String)`
            let arr_ty = Type::Array(Arc::new(self_ty.clone()));
            cls.methods.push(MethodSymbol {
                owner: internal_sym,
                name: Symbol::intern("values"),
                type_params: Vec::new(),
                params: Vec::new(),
                param_names: Vec::new(),
                return_type: arr_ty.clone(),
                throws: Vec::new(),
                access_flags: 0x0001 | 0x0008, // PUBLIC STATIC
                descriptor: Symbol::intern(&method_descriptor(&[], &arr_ty)),
                override_span: None,
                has_default_value: false,
                deprecated: false,
                safe_varargs: false,
                is_polymorphic_signature: false,
                span: cls.name_span,
            });
            let str_ty = Type::string();
            cls.methods.push(MethodSymbol {
                owner: internal_sym,
                name: Symbol::intern("valueOf"),
                type_params: Vec::new(),
                params: vec![str_ty.clone()],
                param_names: vec!["name".to_string()],
                return_type: self_ty.clone(),
                throws: Vec::new(),
                access_flags: 0x0001 | 0x0008, // PUBLIC STATIC
                descriptor: Symbol::intern(&method_descriptor(&[str_ty], &self_ty)),
                override_span: None,
                has_default_value: false,
                deprecated: false,
                safe_varargs: false,
                is_polymorphic_signature: false,
                span: cls.name_span,
            });
            populate_members(
                &mut cls,
                members,
                arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );
            ensure_default_constructor(&mut cls);
        }
        TypeDecl::Record(RecordDecl {
            components,
            members,
            ..
        }) => {
            let mut comp_types = Vec::with_capacity(components.len());
            let mut comp_names = Vec::with_capacity(components.len());
            let mut seen_comps: AHashMap<Symbol, crate::span::Span> = AHashMap::new();
            let mut is_varargs = false;
            for (idx, comp) in components.iter().enumerate() {
                if matches!(
                    comp.name.name.as_str(),
                    "clone"
                        | "finalize"
                        | "getClass"
                        | "hashCode"
                        | "notify"
                        | "notifyAll"
                        | "toString"
                        | "wait"
                ) {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::SYNTAX,
                            comp.name.span,
                            format!("illegal record component name {}", comp.name.name),
                        )
                        .with_help(format!(
                            "rename component `{}` so it does not conflict with `java.lang.Object` methods",
                            comp.name.name
                        )),
                    );
                }
                let comp_sym = comp.name.name;
                if comp.name.name != "<error>"
                    && let Some(prev_span) = seen_comps.insert(comp_sym, comp.name.span)
                {
                    let mut diag = Diagnostic::error(
                        DiagnosticCode::DUPLICATE,
                        comp.name.span,
                        format!("duplicate record component {}", comp.name.name),
                    )
                    .with_help("each record component must have a unique name");
                    if !prev_span.file.is_synthetic() {
                        diag = diag.with_label(Label::secondary(
                            prev_span,
                            format!("previous component `{}` here", comp.name.name),
                        ));
                    }
                    diagnostics.push(diag);
                }
                let mut ty = resolve_type_ref(
                    &comp.ty,
                    &internal_name,
                    file_id,
                    &tv_scope,
                    table,
                    diagnostics,
                );
                if comp.is_varargs {
                    ty = Type::Array(Arc::new(ty));
                    if idx + 1 == components.len() {
                        is_varargs = true;
                    }
                }
                cls.record_components.push(RecordCompSymbol {
                    annotations: comp.annotations.clone(),
                    name: comp.name.name.as_str().to_string(),
                    ty: ty.clone(),
                    span: comp.name.span,
                });
                // Private final component field (blank final so explicit canonical constructors can assign it).
                cls.fields.push(FieldSymbol {
                    owner: internal_sym,
                    name: comp_sym,
                    ty: ty.clone(),
                    access_flags: 0x0002 | 0x0010, // PRIVATE FINAL
                    const_value: None,
                    deprecated: false,
                    has_initializer: false,
                    has_native_annotation: false,
                    span: comp.name.span,
                });
                comp_types.push(ty);
                comp_names.push(comp.name.name.as_str().to_string());
            }

            populate_members(
                &mut cls,
                members,
                arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );

            complete_record_members(&mut cls, members, comp_types, comp_names, is_varargs);
            // Synthesize `equals`, `hashCode`, `toString` if not explicitly declared.
            if !cls
                .methods
                .iter()
                .any(|m| m.name == "equals" && m.descriptor == "(Ljava/lang/Object;)Z")
            {
                cls.methods.push(MethodSymbol {
                    owner: internal_sym,
                    name: Symbol::intern("equals"),
                    type_params: Vec::new(),
                    params: vec![Type::object()],
                    param_names: vec!["o".to_string()],
                    return_type: Type::Primitive(crate::ast::PrimitiveKind::Boolean),
                    throws: Vec::new(),
                    access_flags: 0x0001,
                    descriptor: Symbol::intern("(Ljava/lang/Object;)Z"),
                    override_span: None,
                    has_default_value: false,
                    deprecated: false,
                    safe_varargs: false,
                    is_polymorphic_signature: false,
                    span: cls.name_span,
                });
            }
            if !cls
                .methods
                .iter()
                .any(|m| m.name == "hashCode" && m.descriptor == "()I")
            {
                cls.methods.push(MethodSymbol {
                    owner: internal_sym,
                    name: Symbol::intern("hashCode"),
                    type_params: Vec::new(),
                    params: Vec::new(),
                    param_names: Vec::new(),
                    return_type: Type::Primitive(crate::ast::PrimitiveKind::Int),
                    throws: Vec::new(),
                    access_flags: 0x0001,
                    descriptor: Symbol::intern("()I"),
                    override_span: None,
                    has_default_value: false,
                    deprecated: false,
                    safe_varargs: false,
                    is_polymorphic_signature: false,
                    span: cls.name_span,
                });
            }
            if !cls
                .methods
                .iter()
                .any(|m| m.name == "toString" && m.descriptor == "()Ljava/lang/String;")
            {
                cls.methods.push(MethodSymbol {
                    owner: internal_sym,
                    name: Symbol::intern("toString"),
                    type_params: Vec::new(),
                    params: Vec::new(),
                    param_names: Vec::new(),
                    return_type: Type::string(),
                    throws: Vec::new(),
                    access_flags: 0x0001,
                    descriptor: Symbol::intern("()Ljava/lang/String;"),
                    override_span: None,
                    has_default_value: false,
                    deprecated: false,
                    safe_varargs: false,
                    is_polymorphic_signature: false,
                    span: cls.name_span,
                });
            }
        }
        TypeDecl::Error(_) => {}
    }

    out.push(cls);

    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => &[],
    };
    for m in members {
        if let MemberDecl::Type(nested) = m {
            resolve_type_members(
                nested,
                arena,
                pkg,
                Some(&internal_name),
                file_id,
                table,
                out,
                diagnostics,
            );
        }
    }
}

struct UnregisteredSelf {
    internal_name: Symbol,
    enclosing_class: Option<Symbol>,
    simple_name: Symbol,
    supers: smallvec::SmallVec<Symbol, 4>,
    nested_classes: AHashMap<Symbol, Symbol>,
}

fn build_unregistered_self(cls: &ClassSymbol, table: &SymbolTable) -> Option<UnregisteredSelf> {
    if table.get_source_class_sym(cls.internal_name).is_some() {
        return None;
    }
    let mut supers = smallvec::SmallVec::new();
    if let Some(sc) = cls.super_class.as_ref() {
        let sym = sc.internal_symbol();
        if sym != Symbol::OBJECT && !sc.is_error() {
            supers.push(sym);
        }
    }
    for iface in &cls.interfaces {
        if !iface.is_error() {
            supers.push(iface.internal_symbol());
        }
    }
    if cls.enclosing_class.is_none()
        && supers.is_empty()
        && cls.nested_classes.is_empty()
        && cls.simple_name.is_empty()
    {
        return None;
    }
    Some(UnregisteredSelf {
        internal_name: cls.internal_name,
        enclosing_class: cls.enclosing_class,
        simple_name: cls.simple_name,
        supers,
        nested_classes: cls.nested_classes.clone(),
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Populates fields, methods, constructors, compact constructors, and annotation elements on a ClassSymbol"
)]
fn populate_members(
    cls: &mut ClassSymbol,
    members: &[MemberDecl],
    arena: &AstArena,
    file_id: crate::span::FileId,
    class_tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    let in_interface = cls.is_interface();
    let owner = cls.internal_name;
    let owner_str = owner.as_str();
    let self_ctx = build_unregistered_self(cls, table);
    let static_scope = AHashMap::new();
    let mut seen_fields: AHashMap<Symbol, crate::span::Span> =
        cls.fields.iter().map(|f| (f.name, f.span)).collect();

    for member in members {
        match member {
            MemberDecl::Field(f) => {
                let mods = f.modifiers.flags;
                let access =
                    ModifierFlags::PUBLIC.0 | ModifierFlags::PRIVATE.0 | ModifierFlags::PROTECTED.0;
                let allowed = if in_interface {
                    ModifierFlags::PUBLIC.0 | ModifierFlags::STATIC.0 | ModifierFlags::FINAL.0
                } else {
                    access
                        | ModifierFlags::STATIC.0
                        | ModifierFlags::FINAL.0
                        | ModifierFlags::TRANSIENT.0
                        | ModifierFlags::VOLATILE.0
                };
                if mods.0 & !allowed != 0
                    || (mods.0 & access).count_ones() > 1
                    || mods.contains(ModifierFlags::FINAL) && mods.contains(ModifierFlags::VOLATILE)
                {
                    diagnostics.push(Diagnostic::error(
                        DiagnosticCode::MODIFIER,
                        f.modifiers.span,
                        "illegal combination of field modifiers",
                    ));
                }
                let base_ty = resolve_type_ref_in_class(
                    &f.ty,
                    owner_str,
                    file_id,
                    if in_interface || mods.contains(ModifierFlags::STATIC) {
                        &static_scope
                    } else {
                        class_tv_scope
                    },
                    table,
                    self_ctx.as_ref(),
                    diagnostics,
                );
                let flags = field_access_flags(f.modifiers.flags, in_interface);
                let deprecated = has_resolved_annotation(
                    &f.modifiers.annotations,
                    "Deprecated",
                    "java/lang/Deprecated",
                    owner_str,
                    file_id,
                    table,
                );
                let has_native_annotation = has_resolved_annotation(
                    &f.modifiers.annotations,
                    "Native",
                    "java/lang/annotation/Native",
                    owner_str,
                    file_id,
                    table,
                );
                for decl in &f.declarators {
                    if in_interface && decl.init.is_none() {
                        diagnostics.push(Diagnostic::error(
                            DiagnosticCode::MODIFIER,
                            decl.name.span,
                            "interface fields require an initializer",
                        ));
                    }
                    let mut ty = base_ty.clone();
                    for _ in 0..decl.extra_dims {
                        ty = Type::Array(Arc::new(ty));
                    }
                    let const_value = if (flags & 0x0010) != 0
                        && (ty.is_primitive() || ty.is_string())
                        && let Some(init) = decl.init
                    {
                        eval_const_expr(arena, init, &|_| None).and_then(|v| v.for_declaration(&ty))
                    } else {
                        None
                    };
                    let field_name = decl.name.name;
                    if decl.name.name != "<error>"
                        && let Some(prev_span) = seen_fields.insert(field_name, decl.name.span)
                    {
                        let mut diag = Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            decl.name.span,
                            format!(
                                "variable {} is already defined in class {}",
                                decl.name.name, cls.simple_name
                            ),
                        )
                        .with_help("rename one of the fields or remove the duplicate declaration");
                        if !prev_span.file.is_synthetic() {
                            diag = diag.with_label(Label::secondary(
                                prev_span,
                                format!("previous definition of `{}` here", decl.name.name),
                            ));
                        }
                        diagnostics.push(diag);
                    }
                    cls.fields.push(FieldSymbol {
                        owner,
                        name: field_name,
                        ty,
                        access_flags: flags,
                        const_value,
                        deprecated,
                        has_initializer: decl.init.is_some(),
                        has_native_annotation,
                        span: decl.name.span,
                    });
                }
            }
            MemberDecl::Method(m) => {
                let mut m_tv_scope = if m.modifiers.flags.contains(ModifierFlags::STATIC) {
                    AHashMap::new()
                } else {
                    class_tv_scope.clone()
                };
                let type_params = resolve_type_params_in_class(
                    &m.type_params,
                    method_scope(owner_str, &m.type_params),
                    file_id,
                    &mut m_tv_scope,
                    table,
                    self_ctx.as_ref(),
                    diagnostics,
                );
                let mut ret_ty = resolve_type_ref_in_class(
                    &m.return_type,
                    owner_str,
                    file_id,
                    &m_tv_scope,
                    table,
                    self_ctx.as_ref(),
                    diagnostics,
                );
                for _ in 0..m.extra_return_dims {
                    ret_ty = Type::Array(Arc::new(ret_ty));
                }
                let mut params = Vec::with_capacity(m.params.len());
                let mut param_names = Vec::with_capacity(m.params.len());
                let mut is_varargs = false;
                for (idx, p) in m.params.iter().enumerate() {
                    let mut p_ty = resolve_type_ref_in_class(
                        &p.ty,
                        owner_str,
                        file_id,
                        &m_tv_scope,
                        table,
                        self_ctx.as_ref(),
                        diagnostics,
                    );
                    for _ in 0..p.extra_dims {
                        p_ty = Type::Array(Arc::new(p_ty));
                    }
                    if p.is_varargs {
                        p_ty = Type::Array(Arc::new(p_ty));
                        if idx + 1 == m.params.len() {
                            is_varargs = true;
                        }
                    }
                    params.push(p_ty);
                    param_names.push(p.name.name.as_str().to_string());
                }
                let throws: Vec<Type> = m
                    .throws
                    .iter()
                    .map(|t| {
                        resolve_type_ref_in_class(
                            t,
                            owner_str,
                            file_id,
                            &m_tv_scope,
                            table,
                            self_ctx.as_ref(),
                            diagnostics,
                        )
                    })
                    .collect();
                let flags = method_access_flags(
                    m.modifiers.flags,
                    in_interface,
                    m.body.is_some(),
                    is_varargs,
                );
                let descriptor = Symbol::intern(&method_descriptor(&params, &ret_ty));
                let deprecated = has_resolved_annotation(
                    &m.modifiers.annotations,
                    "Deprecated",
                    "java/lang/Deprecated",
                    owner_str,
                    file_id,
                    table,
                );
                let safe_varargs = has_resolved_annotation(
                    &m.modifiers.annotations,
                    "SafeVarargs",
                    "java/lang/SafeVarargs",
                    owner_str,
                    file_id,
                    table,
                );
                let is_polymorphic_signature = has_resolved_annotation(
                    &m.modifiers.annotations,
                    "PolymorphicSignature",
                    "java/lang/invoke/MethodHandle$PolymorphicSignature",
                    owner_str,
                    file_id,
                    table,
                );
                cls.methods.push(MethodSymbol {
                    owner,
                    name: m.name.name,
                    type_params,
                    params,
                    param_names,
                    return_type: ret_ty,
                    throws,
                    access_flags: flags,
                    descriptor,
                    has_default_value: m.default_value.is_some(),
                    override_span: m
                        .modifiers
                        .annotations
                        .iter()
                        .find(|a| {
                            a.name.parts.last().is_some_and(|id| id.name == "Override") && {
                                let segments: smallvec::SmallVec<&str, 4> =
                                    a.name.parts.iter().map(|id| id.name.as_str()).collect();
                                resolve_type_name(&segments, owner_str, file_id, table).as_deref()
                                    == Some("java/lang/Override")
                            }
                        })
                        .map(|a| a.span),
                    deprecated,
                    safe_varargs,
                    is_polymorphic_signature,
                    span: m.name.span,
                });
            }
            MemberDecl::Constructor(c) => {
                // JLS §8.9.2: enum constructors cannot be `public` or `protected`.
                if cls.kind == ClassKind::Enum {
                    if c.modifiers.flags.contains(ModifierFlags::PUBLIC) {
                        diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                c.modifiers.span,
                                "modifier public not allowed here",
                            )
                            .with_help(
                                "enum constructors are implicitly `private`; remove `public`",
                            ),
                        );
                    } else if c.modifiers.flags.contains(ModifierFlags::PROTECTED) {
                        diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::MODIFIER,
                                c.modifiers.span,
                                "modifier protected not allowed here",
                            )
                            .with_help(
                                "enum constructors are implicitly `private`; remove `protected`",
                            ),
                        );
                    }
                }
                let mut c_tv_scope = class_tv_scope.clone();
                let type_params = resolve_type_params_in_class(
                    &c.type_params,
                    method_scope(owner_str, &c.type_params),
                    file_id,
                    &mut c_tv_scope,
                    table,
                    self_ctx.as_ref(),
                    diagnostics,
                );
                let mut params = Vec::with_capacity(c.params.len());
                let mut param_names = Vec::with_capacity(c.params.len());
                let mut is_varargs = false;
                for (idx, p) in c.params.iter().enumerate() {
                    let mut p_ty = resolve_type_ref_in_class(
                        &p.ty,
                        owner_str,
                        file_id,
                        &c_tv_scope,
                        table,
                        self_ctx.as_ref(),
                        diagnostics,
                    );
                    for _ in 0..p.extra_dims {
                        p_ty = Type::Array(Arc::new(p_ty));
                    }
                    if p.is_varargs {
                        p_ty = Type::Array(Arc::new(p_ty));
                        if idx + 1 == c.params.len() {
                            is_varargs = true;
                        }
                    }
                    params.push(p_ty);
                    param_names.push(p.name.name.as_str().to_string());
                }
                let throws: Vec<Type> = c
                    .throws
                    .iter()
                    .map(|t| {
                        resolve_type_ref_in_class(
                            t,
                            owner_str,
                            file_id,
                            &c_tv_scope,
                            table,
                            self_ctx.as_ref(),
                            diagnostics,
                        )
                    })
                    .collect();
                let mut flags = method_access_flags(c.modifiers.flags, false, true, is_varargs);
                if cls.kind == ClassKind::Enum {
                    flags = (flags & !0x0007) | 0x0002; // Enum constructors are always private
                }
                let descriptor = Symbol::intern(&method_descriptor(&params, &Type::Void));
                let deprecated = has_resolved_annotation(
                    &c.modifiers.annotations,
                    "Deprecated",
                    "java/lang/Deprecated",
                    owner_str,
                    file_id,
                    table,
                );
                let safe_varargs = has_resolved_annotation(
                    &c.modifiers.annotations,
                    "SafeVarargs",
                    "java/lang/SafeVarargs",
                    owner_str,
                    file_id,
                    table,
                );
                cls.methods.push(MethodSymbol {
                    owner,
                    name: Symbol::INIT,
                    type_params,
                    params,
                    param_names,
                    return_type: Type::Void,
                    throws,
                    access_flags: flags,
                    descriptor,
                    override_span: None,
                    has_default_value: false,
                    deprecated,
                    safe_varargs,
                    is_polymorphic_signature: false,
                    span: c.name.span,
                });
            }
            MemberDecl::CompactConstructor(cc) => {
                let params: Vec<Type> = cls
                    .record_components
                    .iter()
                    .map(|rc| rc.ty.clone())
                    .collect();
                let param_names: Vec<String> = cls
                    .record_components
                    .iter()
                    .map(|rc| rc.name.clone())
                    .collect();
                let flags = method_access_flags(cc.modifiers.flags, false, true, false);
                let descriptor = Symbol::intern(&method_descriptor(&params, &Type::Void));
                let deprecated = has_resolved_annotation(
                    &cc.modifiers.annotations,
                    "Deprecated",
                    "java/lang/Deprecated",
                    owner_str,
                    file_id,
                    table,
                );
                let safe_varargs = has_resolved_annotation(
                    &cc.modifiers.annotations,
                    "SafeVarargs",
                    "java/lang/SafeVarargs",
                    owner_str,
                    file_id,
                    table,
                );
                cls.methods.push(MethodSymbol {
                    owner,
                    name: Symbol::INIT,
                    type_params: Vec::new(),
                    params,
                    param_names,
                    return_type: Type::Void,
                    throws: Vec::new(),
                    access_flags: flags,
                    descriptor,
                    override_span: None,
                    has_default_value: false,
                    deprecated,
                    safe_varargs,
                    is_polymorphic_signature: false,
                    span: cc.name.span,
                });
            }
            MemberDecl::Initializer { .. }
            | MemberDecl::Type(_)
            | MemberDecl::Empty(_)
            | MemberDecl::Error(_) => {}
        }
    }
}

fn complete_record_members(
    cls: &mut ClassSymbol,
    members: &[MemberDecl],
    comp_types: Vec<Type>,
    comp_names: Vec<String>,
    is_varargs: bool,
) {
    if is_varargs {
        for member in members {
            if let MemberDecl::CompactConstructor(cc) = member
                && let Some(ctor) = cls
                    .methods
                    .iter_mut()
                    .find(|m| m.is_constructor() && m.span == cc.name.span)
            {
                ctor.access_flags |= 0x0080;
            }
        }
    }
    // Synthesize accessor methods for components not explicitly declared.
    for rc in &cls.record_components {
        let already = cls
            .methods
            .iter()
            .any(|m| m.name == rc.name && m.params.is_empty());
        if !already {
            cls.methods.push(MethodSymbol {
                owner: cls.internal_name,
                name: Symbol::intern(&rc.name),
                type_params: Vec::new(),
                params: Vec::new(),
                param_names: Vec::new(),
                return_type: rc.ty.clone(),
                throws: Vec::new(),
                access_flags: 0x0001, // PUBLIC
                descriptor: Symbol::intern(&method_descriptor(&[], &rc.ty)),
                override_span: None,
                has_default_value: false,
                deprecated: false,
                safe_varargs: false,
                is_polymorphic_signature: false,
                span: rc.span,
            });
        }
    }

    // Synthesize canonical constructor if neither an explicit canonical nor compact constructor was declared.
    let canonical_desc = Symbol::intern(&method_descriptor(&comp_types, &Type::Void));
    let has_canonical = cls
        .methods
        .iter()
        .any(|m| m.is_constructor() && m.descriptor == canonical_desc);
    if !has_canonical {
        let ctor_access = constructor_access(cls) | if is_varargs { 0x0080 } else { 0 };
        cls.methods.push(MethodSymbol {
            owner: cls.internal_name,
            name: Symbol::INIT,
            type_params: Vec::new(),
            params: comp_types,
            param_names: comp_names,
            return_type: Type::Void,
            throws: Vec::new(),
            access_flags: ctor_access,
            descriptor: canonical_desc,
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            span: cls.name_span,
        });
    }
}

pub(super) fn constructor_access(cls: &ClassSymbol) -> u16 {
    if cls.kind == ClassKind::Enum {
        0x0002
    } else {
        method_access_flags(cls.source_modifiers, false, true, false) & 0x0007
    }
}

fn ensure_default_constructor(cls: &mut ClassSymbol) {
    if matches!(cls.kind, ClassKind::Class | ClassKind::Enum)
        && !cls.methods.iter().any(MethodSymbol::is_constructor)
    {
        let access = constructor_access(cls);
        cls.methods.push(MethodSymbol {
            owner: cls.internal_name,
            name: Symbol::INIT,
            type_params: Vec::new(),
            params: Vec::new(),
            param_names: Vec::new(),
            return_type: Type::Void,
            throws: Vec::new(),
            access_flags: access,
            descriptor: Symbol::intern("()V"),
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            span: cls.name_span,
        });
    }
}

fn collect_enclosing_type_vars(table: &SymbolTable, cls: &ClassSymbol) -> AHashMap<Symbol, Type> {
    let mut map = AHashMap::new();
    if !cls.is_inner_class() || cls.is_in_static_context {
        return map;
    }
    let mut cur = cls.enclosing_class;
    while let Some(enc_name) = cur {
        let Some(enc) = table.get_class_sym(enc_name) else {
            break;
        };
        for tp in &enc.type_params {
            map.entry(tp.name).or_insert_with(|| {
                Type::TypeVar(TypeVar {
                    name: tp.name,
                    owner: enc.internal_name,
                    lower_bound: None,
                    upper_bound: Arc::new(tp.upper_bound()),
                    capture_id: 0,
                })
            });
        }
        cur = if enc.is_inner_class() {
            enc.enclosing_class
        } else {
            None
        };
    }
    map
}

pub(crate) fn resolve_type_params(
    params: &[TypeParam],
    owner: &str,
    file_id: crate::span::FileId,
    tv_scope: &mut AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) -> Vec<TypeParamSymbol> {
    resolve_type_params_in_class(
        params,
        (owner, Symbol::intern(owner)),
        file_id,
        tv_scope,
        table,
        None,
        diagnostics,
    )
}

// A method's type names resolve relative to its class, but the variables
// themselves belong to the declaration, even if they shadow class variables.
pub(super) fn method_variable_owner(owner: &str, span: crate::Span) -> Symbol {
    Symbol::intern(&format!("{owner}#{}", span.range.start))
}

fn method_scope<'a>(owner: &'a str, params: &[TypeParam]) -> (&'a str, Symbol) {
    (
        owner,
        params
            .first()
            .map_or(Symbol::EMPTY, |p| method_variable_owner(owner, p.name.span)),
    )
}

pub(super) fn resolve_method_type_params(
    params: &[TypeParam],
    owner: &str,
    file_id: crate::span::FileId,
    tv_scope: &mut AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) -> Vec<TypeParamSymbol> {
    resolve_type_params_in_class(
        params,
        method_scope(owner, params),
        file_id,
        tv_scope,
        table,
        None,
        diagnostics,
    )
}

fn resolve_type_params_in_class(
    params: &[TypeParam],
    (owner, owner_sym): (&str, Symbol),
    file_id: crate::span::FileId,
    tv_scope: &mut AHashMap<Symbol, Type>,
    table: &SymbolTable,
    self_ctx: Option<&UnregisteredSelf>,
    diagnostics: &mut DiagnosticBag,
) -> Vec<TypeParamSymbol> {
    if params.is_empty() {
        return Vec::new();
    }
    // Pre-insert placeholders so recursive bounds like `T extends Comparable<T>` resolve!
    for tp in params {
        let tp_sym = tp.name.name;
        tv_scope.insert(
            tp_sym,
            Type::TypeVar(TypeVar {
                name: tp_sym,
                owner: owner_sym,
                lower_bound: None,
                upper_bound: Arc::new(Type::object()),
                capture_id: 0,
            }),
        );
    }
    let mut result = Vec::with_capacity(params.len());
    let mut pass1_bag = DiagnosticBag::new();
    for tp in params {
        let bounds: Vec<Type> = tp
            .bounds
            .iter()
            .map(|b| {
                resolve_type_ref_in_class(
                    b,
                    owner,
                    file_id,
                    tv_scope,
                    table,
                    self_ctx,
                    &mut pass1_bag,
                )
            })
            .collect();
        let tp_sym = tp.name.name;
        let sym = TypeParamSymbol {
            name: tp_sym,
            bounds,
            span: tp.name.span,
        };
        tv_scope.insert(
            tp_sym,
            Type::TypeVar(TypeVar {
                name: tp_sym,
                owner: owner_sym,
                lower_bound: None,
                upper_bound: Arc::new(sym.upper_bound()),
                capture_id: 0,
            }),
        );
        result.push(sym);
    }
    // If Pass 1 emitted any diagnostics (which may include spurious F-bound errors while `E` still
    // had placeholder `Object` bound), re-resolve bounds now that every type parameter's real upper
    // bound is in `tv_scope` so only genuine errors are emitted!
    if !pass1_bag.items().is_empty() {
        for (tp, sym) in params.iter().zip(result.iter_mut()) {
            sym.bounds = tp
                .bounds
                .iter()
                .map(|b| {
                    resolve_type_ref_in_class(
                        b,
                        owner,
                        file_id,
                        tv_scope,
                        table,
                        self_ctx,
                        diagnostics,
                    )
                })
                .collect();
        }
    }
    // Second pass: refresh self/mutually-recursive bounds (e.g. `E extends Enum<E>`,
    // `K extends AbstractShortCircuitTask<..., K>`) so inner occurrences carry the resolved
    // upper bound rather than the initial `Object` placeholder!
    if !result.is_empty() {
        let mut refresh: AHashMap<Symbol, Type> = AHashMap::with_capacity(result.len());
        for sym in &result {
            if let Some(tv) = tv_scope.get(&sym.name) {
                refresh.insert(sym.name, tv.clone());
            }
        }
        resolve_direct_bounds(&result, owner_sym, &mut refresh);
        for sym in &mut result {
            for b in &mut sym.bounds {
                *b = b.substitute(&refresh);
            }
            tv_scope.insert(
                sym.name,
                Type::TypeVar(TypeVar {
                    name: sym.name,
                    owner: owner_sym,
                    lower_bound: None,
                    upper_bound: Arc::new(sym.upper_bound()),
                    capture_id: 0,
                }),
            );
        }
    }
    result
}

// Resolve direct variable bounds from the end of each chain first. A single
// simultaneous substitution leaves stale Object bounds in A -> B -> C.
// Do not expand F-bounds. Hierarchy checking diagnoses direct cycles.
fn resolve_direct_bounds(
    params: &[TypeParamSymbol],
    owner: Symbol,
    variables: &mut AHashMap<Symbol, Type>,
) {
    let mut visited = AHashSet::new();
    for param in params {
        let mut path = smallvec::SmallVec::<(Symbol, Symbol), 4>::new();
        let mut name = param.name;
        while let Some(Type::TypeVar(tv)) = variables.get(&name)
            && let Type::TypeVar(parent) = tv.upper_bound.as_ref()
            && parent.owner == owner
            && visited.insert(name)
        {
            path.push((name, parent.name));
            name = parent.name;
        }
        for (child, parent) in path.into_iter().rev() {
            if let Some(bound) = variables.get(&parent).cloned()
                && let Some(Type::TypeVar(tv)) = variables.get_mut(&child)
            {
                tv.upper_bound = Arc::new(bound);
            }
        }
    }
}

/// Destination for recorded `(use_span, decl_span)` source type uses when LSP tracking is enabled.
pub(crate) enum TypeUseSink<'a> {
    /// Record header/import uses into `SymbolTable::type_uses` (Phases 1-2).
    Table,
    /// Record body uses into the current file's `UnitSema::type_uses` (Phase 4, keeping `SymbolTable` immutable).
    Unit(&'a mut Vec<(crate::span::Span, crate::span::Span)>),
    /// Discard (used during speculative poly-compatibility checks or when tracking is disabled).
    Ignore,
}

impl TypeUseSink<'_> {
    #[inline]
    fn reborrow(&mut self) -> TypeUseSink<'_> {
        match self {
            Self::Table => TypeUseSink::Table,
            Self::Unit(v) => TypeUseSink::Unit(v),
            Self::Ignore => TypeUseSink::Ignore,
        }
    }

    #[inline]
    fn record(
        &mut self,
        table: &SymbolTable,
        use_span: crate::span::Span,
        decl_span: crate::span::Span,
    ) {
        match self {
            Self::Table => table.record_type_use(use_span, decl_span),
            Self::Unit(v) => v.push((use_span, decl_span)),
            Self::Ignore => {}
        }
    }
}

fn has_resolved_annotation(
    annotations: &[crate::ast::Annotation],
    simple: &str,
    target_internal: &str,
    owner_str: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> bool {
    annotations.iter().any(|a| {
        a.name.parts.last().is_some_and(|p| p.name == simple) && {
            let segments: smallvec::SmallVec<&str, 4> =
                a.name.parts.iter().map(|id| id.name.as_str()).collect();
            resolve_type_name(&segments, owner_str, file_id, table).as_deref()
                == Some(target_internal)
        }
    })
}

fn is_static_member_type_name(table: &SymbolTable, internal_name: &str) -> bool {
    table.get_class(internal_name).is_some_and(|cls| {
        cls.enclosing_class.is_none()
            || cls.source_modifiers.contains(ModifierFlags::STATIC)
            || cls.is_interface()
            || matches!(
                cls.kind,
                ClassKind::Enum | ClassKind::Record | ClassKind::Annotation
            )
    })
}

fn has_named_package_class_prefix(table: &SymbolTable, slash_path: &str) -> bool {
    for (idx, _) in slash_path.rmatch_indices('/') {
        let Some(prefix) = slash_path.get(..idx) else {
            continue;
        };
        if !prefix.contains('/') {
            break;
        }
        if let Some(resolved) = resolve_dotted_to_internal(table, prefix)
            && resolved.contains('/')
        {
            return true;
        }
    }
    false
}

/// Resolve an import path (`"p/Sub/Inherited"` or `"p/Sub/Mid/Leaf"`) to its canonical JVM
/// internal name, walking both direct nested `$` classes and inherited nested types.
fn resolve_import_type_path(table: &SymbolTable, slash_path: &str) -> Option<String> {
    if let Some(direct) = resolve_dotted_to_internal(table, slash_path) {
        return Some(direct);
    }
    for (idx, _) in slash_path.rmatch_indices('/') {
        let Some(prefix) = slash_path.get(..idx) else {
            continue;
        };
        let Some(rest) = slash_path.get(idx + 1..) else {
            continue;
        };
        let Some(mut owner) = resolve_dotted_to_internal(table, prefix) else {
            continue;
        };
        let mut ok = true;
        for seg in rest.split('/') {
            if let Some(next) = find_nested_type_in_hierarchy(table, &owner, seg) {
                owner = next;
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(owner);
        }
    }
    None
}

/// Resolve a syntactic [`TypeRef`] to a canonical [`Type`] within the context of `enclosing_class` and `file_id`.
#[must_use]
pub fn resolve_type_ref(
    ty_ref: &TypeRef,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) -> Type {
    resolve_type_ref_full(
        ty_ref,
        enclosing_class,
        None,
        None,
        file_id,
        tv_scope,
        table,
        None,
        &[],
        diagnostics,
        TypeUseSink::Table,
    )
}

/// Resolve a syntactic [`TypeRef`] routing recorded LSP type uses to `sink` instead of mutating `table`.
#[must_use]
pub(crate) fn resolve_type_ref_recording(
    ty_ref: &TypeRef,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
    sink: TypeUseSink<'_>,
) -> Type {
    resolve_type_ref_full(
        ty_ref,
        enclosing_class,
        None,
        None,
        file_id,
        tv_scope,
        table,
        None,
        &[],
        diagnostics,
        sink,
    )
}

fn resolve_type_ref_in_class(
    ty_ref: &TypeRef,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    self_ctx: Option<&UnregisteredSelf>,
    diagnostics: &mut DiagnosticBag,
) -> Type {
    resolve_type_ref_full(
        ty_ref,
        enclosing_class,
        None,
        None,
        file_id,
        tv_scope,
        table,
        self_ctx,
        &[],
        diagnostics,
        TypeUseSink::Table,
    )
}

fn find_pending_nested_path(
    table: &SymbolTable,
    pending: &[ClassSymbol],
    mut owner: String,
    path: &[&str],
) -> Option<String> {
    for &seg in path {
        let seg_sym = Symbol::lookup(seg);
        if let Some(pcls) = pending.iter().rev().find(|c| c.internal_name == owner) {
            if let Some(ss) = seg_sym
                && let Some(&nested) = pcls.nested_classes.get(&ss)
            {
                owner = nested.as_str().to_string();
                continue;
            }
            let mut found = if let Some(sc) = pcls.super_class.as_ref()
                && !sc.is_error()
            {
                let sc_name = sc.internal_symbol().as_str();
                find_pending_nested_path(table, pending, sc_name.to_string(), &[seg])
                    .or_else(|| find_nested_type_in_hierarchy(table, sc_name, seg))
            } else {
                None
            };
            if found.is_none() {
                for iface in &pcls.interfaces {
                    if !iface.is_error() {
                        let iname = iface.internal_symbol().as_str();
                        found = find_pending_nested_path(table, pending, iname.to_string(), &[seg])
                            .or_else(|| find_nested_type_in_hierarchy(table, iname, seg));
                        if found.is_some() {
                            break;
                        }
                    }
                }
            }
            if let Some(next) = found {
                owner = next;
                continue;
            }
            return None;
        }
        owner = find_nested_type_in_hierarchy(table, &owner, seg)?;
    }
    Some(owner)
}

#[expect(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "Resolves all TypeRef variants including qualified nested types, wildcards, arrays, and generic type arguments"
)]
fn resolve_type_ref_full(
    ty_ref: &TypeRef,
    enclosing_class: &str,
    access_nest: Option<&str>,
    direct_subtype: Option<Symbol>,
    file_id: crate::span::FileId,
    tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    self_ctx: Option<&UnregisteredSelf>,
    pending_classes: &[ClassSymbol],
    diagnostics: &mut DiagnosticBag,
    mut sink: TypeUseSink<'_>,
) -> Type {
    match ty_ref {
        TypeRef::Primitive { kind, .. } => Type::Primitive(*kind),
        TypeRef::Void(_) => Type::Void,
        TypeRef::Var(_) | TypeRef::Error(_) => Type::Error,
        TypeRef::Array { element, .. } => Type::Array(Arc::new(resolve_type_ref_full(
            element,
            enclosing_class,
            access_nest,
            None,
            file_id,
            tv_scope,
            table,
            self_ctx,
            pending_classes,
            diagnostics,
            sink.reborrow(),
        ))),
        TypeRef::Intersection(bounds, _) => Type::Intersection(Arc::from(
            bounds
                .iter()
                .map(|b| {
                    resolve_type_ref_full(
                        b,
                        enclosing_class,
                        access_nest,
                        None,
                        file_id,
                        tv_scope,
                        table,
                        self_ctx,
                        pending_classes,
                        diagnostics,
                        sink.reborrow(),
                    )
                })
                .collect::<Vec<_>>(),
        )),
        TypeRef::Union(alts, _) => Type::Intersection(Arc::from(
            alts.iter()
                .map(|a| {
                    resolve_type_ref_full(
                        a,
                        enclosing_class,
                        access_nest,
                        None,
                        file_id,
                        tv_scope,
                        table,
                        self_ctx,
                        pending_classes,
                        diagnostics,
                        sink.reborrow(),
                    )
                })
                .collect::<Vec<_>>(),
        )),
        TypeRef::Wildcard { .. } => Type::object(),
        TypeRef::Named { segments, span } => {
            if segments.is_empty() || segments.iter().any(|s| s.name.name == "<error>") {
                return Type::Error;
            }
            let names: smallvec::SmallVec<&str, 4> =
                segments.iter().map(|s| s.name.name.as_str()).collect();
            let raw_access_from: &str = access_nest
                .or_else(|| {
                    self_ctx
                        .and_then(|ctx| ctx.enclosing_class)
                        .map(Symbol::as_str)
                })
                .unwrap_or(enclosing_class);
            let access_from = nearest_registered_owner(raw_access_from, table);

            // Check `tv_scope` BEFORE gating on `segments.len() == 1 && first.type_args.is_none()`
            // so local generic classes (`Box<String>`, `Box.Inner`, `new Box<String>() {}`) resolve
            // properly and parameterized/qualified type variables (`T<String>`, `T.Nested`) fail
            // instead of falling through to shadowed outer/top-level classes!
            let mut local_resolved: Option<String> = None;
            if !tv_scope.is_empty()
                && let Some(first) = segments.first()
                && let Some(sym) = Symbol::lookup(&first.name.name)
                && let Some(scoped_ty) = tv_scope.get(&sym)
            {
                match scoped_ty {
                    Type::TypeVar(_) => {
                        if segments.len() == 1 && first.type_args.is_none() {
                            return scoped_ty.clone();
                        }
                        if first.type_args.is_some() {
                            diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::TYPE_MISMATCH,
                                    *span,
                                    format!("type {} does not take parameters", first.name.name),
                                )
                                .with_help(
                                    "type variables cannot be parameterized with type arguments",
                                ),
                            );
                        } else {
                            diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    *span,
                                    format!(
                                        "cannot select from a type variable: {}",
                                        first.name.name
                                    ),
                                )
                                .with_help("nested types cannot be selected from a type variable"),
                            );
                        }
                        return Type::Error;
                    }
                    Type::Class(local_ct) => {
                        if segments.len() == 1 {
                            if first.type_args.is_none() {
                                let has_tps = table
                                    .get_class_sym(local_ct.internal_name)
                                    .is_some_and(|c| !c.type_params.is_empty())
                                    || pending_classes.iter().rev().any(|c| {
                                        c.internal_name == local_ct.internal_name
                                            && !c.type_params.is_empty()
                                    });
                                return Type::Class(ClassType {
                                    internal_name: local_ct.internal_name,
                                    args: crate::types::TypeArgs::EMPTY,
                                    is_raw: has_tps,
                                    owner: local_ct.owner.clone(),
                                });
                            }
                            local_resolved = Some(local_ct.internal_name.as_str().to_string());
                        } else {
                            let rest = names.get(1..).unwrap_or_default();
                            match resolve_member_path(
                                table,
                                file_id,
                                access_from,
                                local_ct.internal_name.as_str().to_string(),
                                rest,
                            ) {
                                TypeNameResolution::Found(found) => {
                                    local_resolved = Some(found);
                                }
                                TypeNameResolution::Ambiguous(a, b) => {
                                    let a_dot = a.replace(['/', '$'], ".");
                                    let b_dot = b.replace(['/', '$'], ".");
                                    diagnostics.push(
                                        Diagnostic::error(
                                            DiagnosticCode::UNRESOLVED,
                                            *span,
                                            format!(
                                                "reference to {} is ambiguous",
                                                names.join(".")
                                            ),
                                        )
                                        .with_detail(
                                            format!("both class {a_dot} and class {b_dot} match"),
                                        ),
                                    );
                                    return Type::Error;
                                }
                                TypeNameResolution::NotFound => {
                                    if let Some(found) = find_pending_nested_path(
                                        table,
                                        pending_classes,
                                        local_ct.internal_name.as_str().to_string(),
                                        rest,
                                    ) {
                                        local_resolved = Some(found);
                                    } else {
                                        diagnostics.push(
                                            Diagnostic::error(
                                                DiagnosticCode::UNRESOLVED,
                                                *span,
                                                "cannot find symbol".to_string(),
                                            )
                                            .with_detail(format!(
                                                "symbol:   class {}",
                                                names.join(".")
                                            )),
                                        );
                                        return Type::Error;
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        if segments.len() == 1 && first.type_args.is_none() {
                            return scoped_ty.clone();
                        }
                    }
                }
            }

            let internal = if let Some(found) = local_resolved {
                found
            } else {
                match resolve_type_name_checked_full(
                    &names,
                    enclosing_class,
                    access_nest,
                    file_id,
                    table,
                    self_ctx,
                ) {
                    TypeNameResolution::Found(n) => n,
                    TypeNameResolution::Ambiguous(a, b) => {
                        let a_dot = a.replace(['/', '$'], ".");
                        let b_dot = b.replace(['/', '$'], ".");
                        diagnostics.push(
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
                    TypeNameResolution::NotFound => {
                        if let [only] = names.as_slice()
                            && table
                                .import_scopes
                                .get(&file_id)
                                .is_some_and(|sc| sc.poisoned_imports.contains(*only))
                        {
                            return Type::Error;
                        }
                        let sugg_span = if let [only] = segments.as_slice() {
                            only.name.span
                        } else {
                            *span
                        };
                        let (help, suggestions) = suggest_unresolved_type_infos(
                            &names,
                            sugg_span,
                            enclosing_class,
                            file_id,
                            table,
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
                        for sugg in suggestions {
                            diag = diag.with_suggestion(sugg);
                        }
                        diagnostics.push(diag);
                        return Type::Error;
                    }
                }
            };

            let internal_sym = Symbol::intern(&internal);
            if table.track_type_uses
                && let Some(cls) = table.get_source_class_sym(internal_sym)
                && let Some(last) = segments.last()
            {
                sink.record(table, last.name.span, cls.name_span);
            }
            let last_args_opt = segments.last().and_then(|s| s.type_args.as_ref());
            let mut resolved_args = Vec::new();
            let mut arg_spans = Vec::new();
            let mut had_prim_arg_error = false;
            let class_has_tps = |sym: Symbol| {
                table
                    .get_class_sym(sym)
                    .is_some_and(|cls| !cls.type_params.is_empty())
                    || pending_classes
                        .iter()
                        .rev()
                        .any(|cls| cls.internal_name == sym && !cls.type_params.is_empty())
            };
            let mut is_raw = if let Some(raw_args) = last_args_opt {
                for a in raw_args {
                    arg_spans.push(a.span());
                    match a {
                        TypeRef::Wildcard { bound, .. } => match bound {
                            None => resolved_args.push(TypeArg::unbounded()),
                            Some(WildcardBound::Extends(u)) => {
                                let resolved = resolve_type_ref_full(
                                    u,
                                    enclosing_class,
                                    access_nest,
                                    None,
                                    file_id,
                                    tv_scope,
                                    table,
                                    self_ctx,
                                    pending_classes,
                                    diagnostics,
                                    sink.reborrow(),
                                );
                                if matches!(resolved, Type::Primitive(_) | Type::Void) {
                                    had_prim_arg_error = true;
                                    diagnostics.push(primitive_type_arg_diag(u.span(), &resolved));
                                    resolved_args.push(TypeArg::Wildcard {
                                        upper: Some(Arc::new(Type::Error)),
                                        lower: None,
                                    });
                                } else {
                                    resolved_args.push(TypeArg::Wildcard {
                                        upper: Some(Arc::new(resolved)),
                                        lower: None,
                                    });
                                }
                            }
                            Some(WildcardBound::Super(l)) => {
                                let resolved = resolve_type_ref_full(
                                    l,
                                    enclosing_class,
                                    access_nest,
                                    None,
                                    file_id,
                                    tv_scope,
                                    table,
                                    self_ctx,
                                    pending_classes,
                                    diagnostics,
                                    sink.reborrow(),
                                );
                                if matches!(resolved, Type::Primitive(_) | Type::Void) {
                                    had_prim_arg_error = true;
                                    diagnostics.push(primitive_type_arg_diag(l.span(), &resolved));
                                    resolved_args.push(TypeArg::Wildcard {
                                        upper: None,
                                        lower: Some(Arc::new(Type::Error)),
                                    });
                                } else {
                                    resolved_args.push(TypeArg::Wildcard {
                                        upper: None,
                                        lower: Some(Arc::new(resolved)),
                                    });
                                }
                            }
                        },
                        other => {
                            let resolved = resolve_type_ref_full(
                                other,
                                enclosing_class,
                                access_nest,
                                None,
                                file_id,
                                tv_scope,
                                table,
                                self_ctx,
                                pending_classes,
                                diagnostics,
                                sink.reborrow(),
                            );
                            if matches!(resolved, Type::Primitive(_) | Type::Void) {
                                had_prim_arg_error = true;
                                diagnostics.push(primitive_type_arg_diag(other.span(), &resolved));
                                resolved_args.push(TypeArg::Exact(Type::Error));
                            } else {
                                resolved_args.push(TypeArg::Exact(resolved));
                            }
                        }
                    }
                }
                // Diamond `<>` has `raw_args.is_empty()`; keep `is_raw = true` until Phase 4 diamond
                // inference populates concrete type args so supertypes aren't polluted with `<Object>`.
                raw_args.is_empty() && class_has_tps(internal_sym)
            } else {
                class_has_tps(internal_sym)
            };

            // Attach enclosing outer class type arguments for non-static inner classes of
            // parameterized outer classes (e.g. `ClassSpecializer<T, K, S>.SpeciesData`,
            // `AbstractClassLoaderValue<CLV, V>.Sub<K>`, `NavigableSubMap<K, V>.SubMapKeyIterator`).
            let mut owner: Option<Arc<ClassType>> = None;
            if let Some(prefix) = segments.get(..segments.len().saturating_sub(1))
                && !prefix.is_empty()
                && let Some(outer_idx) = prefix.iter().rposition(|s| s.type_args.is_some())
                && let Some(outer_segs) = segments.get(..=outer_idx)
            {
                let outer_ref = TypeRef::Named {
                    segments: outer_segs.to_vec(),
                    span: *span,
                };
                if let Type::Class(outer_ct) = resolve_type_ref_full(
                    &outer_ref,
                    enclosing_class,
                    access_nest,
                    None,
                    file_id,
                    tv_scope,
                    table,
                    self_ctx,
                    pending_classes,
                    diagnostics,
                    sink.reborrow(),
                ) && (!outer_ct.args.is_empty() || outer_ct.owner.is_some())
                {
                    owner = Some(Arc::new(outer_ct));
                }
            }
            let mut explicit_raw_outer = false;
            if owner.is_none()
                && segments.len() > 1
                && let Some(prefix) = segments.get(..segments.len().saturating_sub(1))
                && (table
                    .get_class_sym(internal_sym)
                    .is_some_and(|cls| cls.is_inner_class())
                    || pending_classes
                        .iter()
                        .rev()
                        .any(|cls| cls.internal_name == internal_sym && cls.is_inner_class()))
            {
                let prefix_names: smallvec::SmallVec<&str, 4> =
                    prefix.iter().map(|s| s.name.name.as_str()).collect();
                let prefix_sym = if prefix.len() == 1
                    && let Some(first) = prefix.first()
                    && let Some(sym) = Symbol::lookup(&first.name.name)
                    && let Some(Type::Class(lct)) = tv_scope.get(&sym)
                {
                    Some(lct.internal_name)
                } else {
                    resolve_type_name(&prefix_names, enclosing_class, file_id, table)
                        .map(|s| Symbol::intern(&s))
                };
                if let Some(psym) = prefix_sym
                    && class_has_tps(psym)
                {
                    explicit_raw_outer = true;
                }
            }
            if explicit_raw_outer {
                is_raw = true;
            } else if owner.is_none() && !is_raw {
                // A raw inner type also erases the enclosing type (JLS 4.8).
                owner = infer_inner_class_owner_scoped(
                    &internal,
                    enclosing_class,
                    Some(tv_scope),
                    table,
                )
                .map(Arc::new);
            }

            if !had_prim_arg_error && let Some(raw_args) = last_args_opt {
                validate_class_type_args(
                    table,
                    internal_sym,
                    direct_subtype,
                    owner.as_deref(),
                    raw_args.len(),
                    &resolved_args,
                    &arg_spans,
                    *span,
                    diagnostics,
                );
            }

            Type::Class(ClassType {
                internal_name: internal_sym,
                args: resolved_args.into(),
                is_raw,
                owner,
            })
        }
    }
}

/// Build the default parameterized [`ClassType`] for `cls` using `tv_scope` (when available) so
/// self-referential header bounds (`class Outer<T extends Inner> { class Inner {} }`) emit the
/// current pass's `Object`-bounded placeholder `TypeVar`s instead of recursively unfolding
/// `Outer.type_params` from previous fixed-point passes.
fn scoped_default_class_type_with_owner(
    table: &SymbolTable,
    cls: &ClassSymbol,
    tv_scope: &AHashMap<Symbol, Type>,
    depth: u8,
) -> ClassType {
    let args: crate::types::TypeArgs = cls
        .type_params
        .iter()
        .map(|tp| {
            if let Some(Type::TypeVar(tv)) = tv_scope.get(&tp.name)
                && tv.owner == cls.internal_name
            {
                return TypeArg::Exact(Type::TypeVar(tv.clone()));
            }
            TypeArg::Exact(Type::TypeVar(TypeVar {
                name: tp.name,
                owner: cls.internal_name,
                lower_bound: None,
                upper_bound: Arc::new(Type::object()),
                capture_id: 0,
            }))
        })
        .collect();
    let owner = if depth < 8
        && cls.is_inner_class()
        && let Some(enc_name) = cls.enclosing_class
        && let Some(enc_cls) = table.get_class_sym(enc_name)
    {
        let oct = scoped_default_class_type_with_owner(table, &enc_cls, tv_scope, depth + 1);
        (!oct.args.is_empty() || oct.owner.is_some()).then(|| Arc::new(oct))
    } else {
        None
    };
    ClassType {
        internal_name: cls.internal_name,
        args,
        is_raw: false,
        owner,
    }
}

/// Infer the implicit enclosing outer [`ClassType`] when referencing a non-static inner class
/// `internal` from within `enclosing_class` (or a subclass/nested class of its enclosing generic class).
pub(crate) fn infer_inner_class_owner(
    internal: &str,
    enclosing_class: &str,
    table: &SymbolTable,
) -> Option<ClassType> {
    infer_inner_class_owner_scoped(internal, enclosing_class, None, table)
}

fn infer_inner_class_owner_scoped(
    internal: &str,
    enclosing_class: &str,
    tv_scope: Option<&AHashMap<Symbol, Type>>,
    table: &SymbolTable,
) -> Option<ClassType> {
    if enclosing_class.is_empty() {
        return None;
    }
    let cls = table.get_class(internal)?;
    if !cls.is_inner_class() {
        return None;
    }
    let enc_owner_sym = cls.enclosing_class?;
    let enc_owner_cls = table.get_class_sym(enc_owner_sym)?;
    if enc_owner_cls.type_params.is_empty() && !enc_owner_cls.is_inner_class() {
        return None;
    }
    let mut cur = Symbol::lookup(enclosing_class);
    let mut depth = 0u8;
    while let Some(cur_sym) = cur.take()
        && depth < 8
    {
        depth += 1;
        let Some(cur_cls) = table.get_class_sym(cur_sym) else {
            break;
        };
        if cur_sym == enc_owner_sym {
            let owner_ct = if let Some(scope) = tv_scope {
                scoped_default_class_type_with_owner(table, &cur_cls, scope, 0)
            } else {
                crate::sema::env::default_class_type_with_owner(table, &cur_cls)
            };
            if !owner_ct.args.is_empty() || owner_ct.owner.is_some() {
                return Some(owner_ct);
            }
            return None;
        }
        if crate::types::hierarchy::is_erased_subtype(table, cur_sym, enc_owner_sym) {
            let cur_ct = if let Some(scope) = tv_scope {
                scoped_default_class_type_with_owner(table, &cur_cls, scope, 0)
            } else {
                crate::sema::env::default_class_type_with_owner(table, &cur_cls)
            };
            if let Some(proj) =
                crate::types::hierarchy::project_supertype(table, &cur_ct, enc_owner_sym)
                && (!proj.args.is_empty() || proj.owner.is_some())
            {
                return Some(proj);
            }
        }
        cur = cur_cls.enclosing_class;
    }
    None
}

/// Result of resolving a simple or qualified Java type name with ambiguity detection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypeNameResolution {
    /// Uniquely resolved to a JVM internal class name.
    Found(String),
    /// Multiple distinct accessible types matched at the same import precedence tier.
    Ambiguous(String, String),
    /// No accessible type matched.
    NotFound,
}

/// Resolve a simple or qualified Java type name (`["Map", "Entry"]`, `["java", "util", "List"]`)
/// to its JVM internal name (`"java/util/Map$Entry"`, `"java/util/List"`).
#[must_use]
pub fn resolve_type_name(
    segments: &[&str],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> Option<String> {
    match resolve_type_name_checked(segments, enclosing_class, file_id, table) {
        TypeNameResolution::Found(n) => Some(n),
        TypeNameResolution::Ambiguous(first, _) => Some(first),
        TypeNameResolution::NotFound => None,
    }
}

/// Resolve a simple or qualified Java type name, reporting ambiguity when two distinct accessible
/// types match at the same on-demand import tier (JLS §6.5.5.1 / §7.5.2).
#[must_use]
pub fn resolve_type_name_checked(
    segments: &[&str],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> TypeNameResolution {
    resolve_type_name_checked_full(segments, enclosing_class, None, file_id, table, None)
}

fn resolve_type_name_checked_full(
    segments: &[&str],
    enclosing_class: &str,
    access_nest: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    self_ctx: Option<&UnregisteredSelf>,
) -> TypeNameResolution {
    if segments.is_empty() {
        return TypeNameResolution::NotFound;
    }

    // Case 1: single simple name `Foo`
    if segments.len() == 1 {
        let Some(&name) = segments.first() else {
            return TypeNameResolution::NotFound;
        };
        return resolve_simple_type_name_checked_full(
            name,
            enclosing_class,
            access_nest,
            file_id,
            table,
            self_ctx,
        );
    }

    // A local/anonymous class being entered has no table entry yet. Check
    // visibility from its nearest registered lexical owner in the same nest,
    // or from `access_nest` when resolving a class header's `extends`/`implements`.
    let raw_access_from: &str = access_nest
        .or_else(|| {
            self_ctx
                .and_then(|ctx| ctx.enclosing_class)
                .map(Symbol::as_str)
        })
        .unwrap_or(enclosing_class);
    let access_from = nearest_registered_owner(raw_access_from, table);
    // Case 2: qualified name `a.b.C` or `Outer.Inner`
    // First try resolving `segments[0]` as a simple class name in scope, then follow nested classes `$`!
    if let Some(&first_seg) = segments.first() {
        match resolve_simple_type_name_checked_full(
            first_seg,
            enclosing_class,
            access_nest,
            file_id,
            table,
            self_ctx,
        ) {
            TypeNameResolution::Found(cur) => {
                let result = resolve_member_path(
                    table,
                    file_id,
                    access_from,
                    cur,
                    segments.get(1..).unwrap_or_default(),
                );
                if result != TypeNameResolution::NotFound {
                    return result;
                }
            }
            TypeNameResolution::Ambiguous(a, b) => {
                // Only report ambiguity if `segments` isn't a valid fully-qualified package name!
                let joined = segments.join("/");
                if let Some(fqn) = resolve_dotted_to_internal(table, &joined)
                    .filter(|name| table.visible_type(file_id, name, access_from))
                {
                    return TypeNameResolution::Found(fqn);
                }
                return TypeNameResolution::Ambiguous(a, b);
            }
            TypeNameResolution::NotFound => {}
        }
    }

    // Otherwise try fully-qualified package + class + nested class split (`a/b/Outer$Inner`).
    let joined = segments.join("/");
    if let Some(name) = resolve_dotted_to_internal(table, &joined)
        .filter(|name| table.visible_type(file_id, name, access_from))
    {
        return TypeNameResolution::Found(name);
    }
    // A fully qualified inherited type (p.Sub.N) has no p/Sub$N class file.
    // Resolve the package and accessible class first, then walk member types.
    for (prefix, _) in joined.rmatch_indices('/') {
        let Some(owner) = joined.get(..prefix) else {
            continue;
        };
        if table.visible_type(file_id, owner, access_from) {
            let count = owner.split('/').count();
            return resolve_member_path(
                table,
                file_id,
                access_from,
                owner.to_string(),
                segments.get(count..).unwrap_or_default(),
            );
        }
    }
    TypeNameResolution::NotFound
}

fn resolve_member_path(
    table: &SymbolTable,
    file_id: crate::span::FileId,
    access_from: &str,
    mut owner: String,
    path: &[&str],
) -> TypeNameResolution {
    for name in path {
        match resolve_nested_type(table, &owner, name) {
            TypeNameResolution::Found(nested) => {
                // For a genuinely `public` inherited member (checked via source modifiers, not
                // bytecode `ACC_PUBLIC` which JVM sets on `protected` nested classes) that is
                // module-accessible, the accessible qualifier is sufficient even when its
                // declaring class is package-private.
                if !table.visible_type(file_id, &nested, access_from)
                    && !table.get_class(&nested).is_some_and(|cls| {
                        cls.source_modifiers.contains(ModifierFlags::PUBLIC)
                            && table.module_accessible(file_id, &nested)
                    })
                {
                    return TypeNameResolution::NotFound;
                }
                owner = nested;
            }
            other => return other,
        }
    }
    TypeNameResolution::Found(owner)
}

/// Resolve a simple (unqualified) type name according to JLS §6.5.5 lookup order.
#[must_use]
pub fn resolve_simple_type_name(
    name: &str,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> Option<String> {
    match resolve_simple_type_name_checked(name, enclosing_class, file_id, table) {
        TypeNameResolution::Found(n) => Some(n),
        TypeNameResolution::Ambiguous(first, _) => Some(first),
        TypeNameResolution::NotFound => None,
    }
}

/// Resolve a simple (unqualified) type name according to JLS §6.5.5.1 precedence tiers with
/// ambiguity detection across on-demand imports:
/// 1. Enclosing class & its nested / inherited nested member types
/// 2. Explicit single-type imports & single static imports of nested types
/// 3. Types in the same package
/// 4. Explicit on-demand imports (`import pkg.*`, `import Outer.*`, `import static Outer.*`) + `java.lang.*`
/// 5. Module on-demand imports (`import module M`, JEP 512 implicit `java.base`)
#[must_use]
pub fn resolve_simple_type_name_checked(
    name: &str,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> TypeNameResolution {
    resolve_simple_type_name_checked_full(name, enclosing_class, None, file_id, table, None)
}

fn nearest_registered_owner<'a>(mut owner: &'a str, table: &SymbolTable) -> &'a str {
    while !owner.is_empty() && table.get_source_class(owner).is_none() {
        let Some((outer, _)) = owner.rsplit_once('$') else {
            break;
        };
        owner = outer;
    }
    owner
}

/// Format `{prefix}/{name}` (or `name` when `prefix.is_empty()`) into a stack buffer for
/// zero-allocation classpath/symbol probes, falling back to a heap `String` only for names > 256 B.
#[inline]
fn with_pkg_class<R>(pkg: &str, name: &str, f: impl FnOnce(&str) -> R) -> R {
    if pkg.is_empty() {
        return f(name);
    }
    let needed = pkg.len() + 1 + name.len();
    if needed <= 256 {
        let mut buf = [0u8; 256];
        let mut cursor = std::io::Cursor::new(&mut buf[..]);
        let ok = std::io::Write::write_all(&mut cursor, pkg.as_bytes()).is_ok()
            && std::io::Write::write_all(&mut cursor, b"/").is_ok()
            && std::io::Write::write_all(&mut cursor, name.as_bytes()).is_ok();
        if ok
            && let Some(slice) = buf.get(..needed)
            && let Ok(s) = std::str::from_utf8(slice)
        {
            return f(s);
        }
    }
    let owned = format!("{pkg}/{name}");
    f(&owned)
}

#[expect(
    clippy::too_many_lines,
    reason = "Implements JLS §6.5.5.1 5-tier lookup with distinct-accessible ambiguity detection"
)]
fn resolve_simple_type_name_checked_full(
    name: &str,
    enclosing_class: &str,
    access_nest: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    self_ctx: Option<&UnregisteredSelf>,
) -> TypeNameResolution {
    let raw_lookup_owner: &str = match self_ctx.and_then(|ctx| ctx.enclosing_class) {
        Some(sym) => sym.as_str(),
        None => enclosing_class,
    };
    let lookup_owner = nearest_registered_owner(raw_lookup_owner, table);
    let raw_access_from: &str = access_nest.unwrap_or(raw_lookup_owner);
    let access_from = nearest_registered_owner(raw_access_from, table);
    // 1. Walk enclosing classes outwards
    if !enclosing_class.is_empty() {
        if let Some(sc) = self_ctx
            && sc.internal_name == enclosing_class
        {
            if !sc.simple_name.is_empty() && sc.simple_name == name {
                return TypeNameResolution::Found(sc.internal_name.as_str().to_string());
            }
            if let Some(sn_sym) = Symbol::lookup(name)
                && let Some(&nested) = sc.nested_classes.get(&sn_sym)
            {
                return TypeNameResolution::Found(nested.as_str().to_string());
            }
            let mut found = None;
            for &sup in &sc.supers {
                match resolve_nested_type(table, sup.as_str(), name) {
                    TypeNameResolution::Found(nested)
                        if is_inherited_nested_accessible_via_super(
                            table,
                            access_from,
                            sup,
                            &nested,
                        ) =>
                    {
                        if let Some(previous) = found
                            && previous != nested
                        {
                            return TypeNameResolution::Ambiguous(previous, nested);
                        }
                        found = Some(nested);
                    }
                    ambiguity @ TypeNameResolution::Ambiguous(..) => return ambiguity,
                    _ => {}
                }
            }
            if let Some(nested) = found {
                return TypeNameResolution::Found(nested);
            }
        }
        let mut cur: Option<&str> = Some(lookup_owner);
        while let Some(cls_name) = cur {
            if let Some(cls) = table.get_class(cls_name) {
                if cls.simple_name == name {
                    return TypeNameResolution::Found(cls.internal_name.as_str().to_string());
                }
                let result = resolve_nested_type(table, cls_name, name);
                if result != TypeNameResolution::NotFound {
                    return result;
                }
                cur = cls.enclosing_class.map(Symbol::as_str);
            } else if let Some((outer, _)) = cls_name.rsplit_once('$') {
                cur = Some(outer);
            } else {
                break;
            }
        }
    }

    let scope = table.import_scopes.get(&file_id);

    // 2. Single-type imports & single static imports
    if let Some(sc) = scope {
        if let Some(target) = sc.single_types.get(name)
            && target.contains('/')
            && table.visible_type(file_id, target, access_from)
        {
            return TypeNameResolution::Found(target.clone());
        }
        if let Some(pairs) = sc.single_statics.get(name) {
            for (owner, mem) in pairs {
                if owner.contains('/')
                    && let Some(nested) = find_nested_type_in_hierarchy(table, owner, mem)
                    && nested.contains('/')
                    && is_static_member_type_name(table, &nested)
                    && table.visible_type(file_id, &nested, access_from)
                {
                    return TypeNameResolution::Found(nested);
                }
            }
        }
    }

    // 3. Same package
    if let Some(sc) = scope {
        if let Some(found) = with_pkg_class(&sc.package, name, |candidate| {
            table
                .visible_type(file_id, candidate, access_from)
                .then(|| candidate.to_string())
        }) {
            return TypeNameResolution::Found(found);
        }
    } else if table.visible_type(file_id, name, access_from) {
        return TypeNameResolution::Found(name.to_string());
    }

    // 4. Explicit on-demand imports (`import Outer.*`, `import static Outer.*`, `import pkg.*`, `java.lang.*`)
    if let Some(sc) = scope {
        let mut tier4: Vec<String> = Vec::new();
        let push_unique = |cand: String, list: &mut Vec<String>| {
            if !list.contains(&cand) {
                list.push(cand);
            }
        };
        // Type-import-on-demand requires a canonical name (JLS §7.5.2).
        // Only static imports can bring in inherited member types.
        for owner in &sc.on_demand_classes {
            if owner.contains('/')
                && let Some(nested) = find_nested_type_in_hierarchy(table, owner, name)
                && nested
                    .strip_prefix(owner.as_str())
                    .and_then(|s| s.strip_prefix('$'))
                    == Some(name)
                && table.visible_type(file_id, &nested, access_from)
            {
                push_unique(nested, &mut tier4);
            }
        }
        for owner in &sc.static_on_demand {
            if owner.contains('/')
                && let Some(nested) = find_nested_type_in_hierarchy(table, owner, name)
                && nested.contains('/')
                && is_static_member_type_name(table, &nested)
                && table.visible_type(file_id, &nested, access_from)
            {
                push_unique(nested, &mut tier4);
            }
        }
        for pkg in &sc.on_demand_packages {
            if let Some(found) = with_pkg_class(pkg, name, |candidate| {
                table
                    .visible_type(file_id, candidate, access_from)
                    .then(|| candidate.to_string())
            }) {
                push_unique(found, &mut tier4);
            }
        }
        match tier4.len() {
            1 => return TypeNameResolution::Found(tier4.swap_remove(0)),
            n if n >= 2 => {
                return TypeNameResolution::Ambiguous(tier4.remove(0), tier4.remove(0));
            }
            _ => {}
        }

        // 5. Module on-demand imports (`import module M`, JEP 512 implicit `java.base`)
        let mut tier5: Vec<String> = Vec::new();
        for pkg in &sc.module_on_demand_packages {
            if let Some(found) = with_pkg_class(pkg, name, |candidate| {
                table
                    .visible_type(file_id, candidate, access_from)
                    .then(|| candidate.to_string())
            }) {
                push_unique(found, &mut tier5);
            }
        }
        match tier5.len() {
            1 => return TypeNameResolution::Found(tier5.swap_remove(0)),
            n if n >= 2 => {
                return TypeNameResolution::Ambiguous(tier5.remove(0), tier5.remove(0));
            }
            _ => {}
        }
    } else if let Some(found) = with_pkg_class("java/lang", name, |jl| {
        table
            .visible_type(file_id, jl, access_from)
            .then(|| jl.to_string())
    }) {
        return TypeNameResolution::Found(found);
    }

    TypeNameResolution::NotFound
}

/// Validate explicit generic type arguments against a class's declared type parameters (JLS §4.5):
/// rejects non-generic parameterization, arity mismatches, and out-of-bounds type arguments.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "shared generic type argument validator checking arity and declared bounds"
)]
pub(crate) fn validate_class_type_args(
    table: &SymbolTable,
    internal_sym: Symbol,
    direct_subtype: Option<Symbol>,
    owner: Option<&ClassType>,
    raw_arg_count: usize,
    resolved_args: &[TypeArg],
    arg_spans: &[crate::span::Span],
    type_span: crate::span::Span,
    diagnostics: &mut DiagnosticBag,
) {
    // Diamond `<>` (`raw_arg_count == 0`): only reject if class is non-generic.
    let Some(cls) = table.get_class_sym(internal_sym) else {
        return;
    };
    if raw_arg_count == 0 {
        if cls.type_params.is_empty() {
            diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    type_span,
                    format!(
                        "type {} does not take parameters",
                        internal_sym.replace(['/', '$'], ".")
                    ),
                )
                .with_help("remove `<>` from this non-generic type"),
            );
        }
        return;
    }

    if cls.type_params.is_empty() {
        diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::TYPE_MISMATCH,
                type_span,
                format!(
                    "type {} does not take parameters",
                    internal_sym.replace(['/', '$'], ".")
                ),
            )
            .with_help("remove the `<...>` type arguments from this non-generic type"),
        );
        return;
    }

    if resolved_args.len() != cls.type_params.len() {
        let tp_names: String = cls
            .type_params
            .iter()
            .map(|tp| tp.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let mut diag = Diagnostic::error(
            DiagnosticCode::TYPE_MISMATCH,
            type_span,
            format!(
                "wrong number of type arguments; required {}",
                cls.type_params.len()
            ),
        )
        .with_note(format!(
            "`{}<{tp_names}>` expects {} type {}, but {} {} supplied",
            cls.simple_name,
            cls.type_params.len(),
            if cls.type_params.len() == 1 {
                "argument"
            } else {
                "arguments"
            },
            resolved_args.len(),
            if resolved_args.len() == 1 {
                "was"
            } else {
                "were"
            }
        ))
        .with_help(format!(
            "supply exactly {} type {} for `{}<{tp_names}>`, or omit `<>` for a raw type",
            cls.type_params.len(),
            if cls.type_params.len() == 1 {
                "argument"
            } else {
                "arguments"
            },
            cls.simple_name,
        ));
        if !cls.name_span.file.is_synthetic() && cls.name_span != type_span {
            diag = diag.with_label(Label::secondary(
                cls.name_span,
                format!("`{}<{tp_names}>` declared here", cls.simple_name),
            ));
        }
        diagnostics.push(diag);
        return;
    }

    // Check type-parameter bounds when none of the arguments is an error/primitive placeholder.
    let mut theta: AHashMap<Symbol, Type> = owner.map_or_else(AHashMap::new, |o| {
        crate::types::hierarchy::build_type_param_subst(table, o)
    });
    let mut wildcard_params = smallvec::SmallVec::<Symbol, 2>::new();
    for (tp, arg) in cls.type_params.iter().zip(resolved_args.iter()) {
        if arg.contains_error() {
            return;
        }
        match arg {
            TypeArg::Exact(t) => {
                if matches!(t, Type::Primitive(_) | Type::Void) {
                    return;
                }
                theta.insert(tp.name, t.clone());
            }
            TypeArg::Wildcard { upper, lower } => {
                wildcard_params.push(tp.name);
                let bound_ty = upper
                    .as_deref()
                    .or(lower.as_deref())
                    .cloned()
                    .unwrap_or_else(|| tp.upper_bound());
                theta.insert(tp.name, bound_ty);
            }
        }
    }

    for (idx, (tp, arg)) in cls.type_params.iter().zip(resolved_args.iter()).enumerate() {
        let arg_span = arg_spans.get(idx).copied().unwrap_or(type_span);
        for bound in &tp.bounds {
            // Only relax dependent bounds. A wildcard in a different parameter
            // cannot change the meaning of an independent parameterized bound.
            let depends_on_wildcard = wildcard_params
                .iter()
                .any(|&name| super::check::type_mentions_var(bound, name));
            // In Y extends X, a wildcard X denotes a capture, not its upper
            // bound. An exact Y or a lower bound must be below that capture.
            let mut eff_bound = if let Type::TypeVar(tv) = bound
                && depends_on_wildcard
                && let Some(pos) = cls.type_params.iter().position(|p| p.name == tv.name)
                && let Some(TypeArg::Wildcard { lower, .. }) = resolved_args.get(pos)
                && (lower.is_none() || !matches!(arg, TypeArg::Wildcard { upper: Some(_), .. }))
            {
                let mut ct = ClassType::parameterized(internal_sym, resolved_args.to_vec());
                ct.owner = owner.cloned().map(Arc::new);
                let captured = crate::types::hierarchy::capture_conversion(table, &ct);
                match captured.args.get(pos) {
                    Some(TypeArg::Exact(t)) => t.clone(),
                    _ => bound.substitute(&theta),
                }
            } else {
                bound.substitute(&theta)
            };
            // Preserve the range of a wildcard used as a bound argument.
            // For B extends Comparable<A>, String implements Comparable<String>,
            // so A must actually permit String, even if it is a wildcard.
            if depends_on_wildcard
                && let (Type::Class(original), Type::Class(effective)) = (bound, &mut eff_bound)
            {
                effective.args = original
                    .args
                    .iter()
                    .zip(effective.args.iter())
                    .map(|(src, dst)| {
                        if let TypeArg::Exact(Type::TypeVar(tv)) = src
                            && let Some((_, wildcard @ TypeArg::Wildcard { .. })) = cls
                                .type_params
                                .iter()
                                .zip(resolved_args)
                                .find(|(p, _)| p.name == tv.name)
                        {
                            return wildcard.clone();
                        }
                        dst.clone()
                    })
                    .collect();
            }
            if eff_bound.is_object() || eff_bound.is_error() {
                continue;
            }
            // A local class is not registered until its header has been resolved.
            // For class C implements Sink<T, C> the declaration itself proves the
            // bound C extends Sink<T, C>. Nested type arguments get no such proof.
            if let (Some(sub), TypeArg::Exact(Type::Class(actual)), Type::Class(required)) =
                (direct_subtype, arg, &eff_bound)
                && actual.internal_name == sub
                && required.internal_name == internal_sym
                && required.args.as_ref() == resolved_args
                && required.owner.as_deref() == owner
            {
                continue;
            }
            let ok = match arg {
                TypeArg::Exact(actual) => {
                    crate::types::hierarchy::is_subtype(table, actual, &eff_bound)
                }
                TypeArg::Wildcard {
                    upper: Some(u),
                    lower: None,
                } => {
                    if u.is_error() {
                        true
                    } else if matches!(&eff_bound, Type::TypeVar(tv) if tv.lower_bound.is_some())
                        && table
                            .get_class_sym(u.internal_symbol())
                            .is_some_and(|c| !c.is_interface())
                    {
                        // Two class bounds of a capture must be comparable
                        // (JLS §5.1.10). An interface can form an intersection.
                        crate::types::hierarchy::is_subtype(table, &eff_bound, u)
                            || crate::types::hierarchy::is_subtype(table, u, &eff_bound)
                    } else {
                        // JLS §4.5: check cast-compatibility WITHOUT erasing type arguments so
                        // `Box<? extends List<Integer>>` is rejected for `T extends ArrayList<String>`,
                        // while `? extends InterfaceB` for `T extends InterfaceA` remains allowed.
                        crate::types::hierarchy::is_castable(table, &eff_bound, u)
                    }
                }
                TypeArg::Wildcard {
                    upper: None,
                    lower: Some(l),
                } => l.is_error() || crate::types::hierarchy::is_subtype(table, l, &eff_bound),
                TypeArg::Wildcard { .. } => true,
            };
            if !ok {
                let arg_disp = match arg {
                    TypeArg::Exact(t) => t.to_string(),
                    TypeArg::Wildcard { upper: Some(u), .. } => format!("? extends {u}"),
                    TypeArg::Wildcard { lower: Some(l), .. } => format!("? super {l}"),
                    TypeArg::Wildcard { .. } => "?".to_string(),
                };
                let mut diag = Diagnostic::error(
                    DiagnosticCode::TYPE_MISMATCH,
                    arg_span,
                    format!(
                        "type argument {arg_disp} is not within bounds of type-variable {}",
                        tp.name
                    ),
                )
                .with_help(format!("supply a type that extends `{eff_bound}`"));
                if !cls.name_span.file.is_synthetic() && cls.name_span != arg_span {
                    diag = diag.with_label(Label::secondary(
                        cls.name_span,
                        format!(
                            "type parameter `{}` declared on `{}` with bound `{eff_bound}`",
                            tp.name, cls.simple_name
                        ),
                    ));
                }
                diagnostics.push(diag);
                break;
            }
        }
    }
}

/// JLS §8.1.6 / §9.1.4: populate implicit `permitted_subclasses` for `sealed` classes/interfaces
/// declared without a `permits` clause using all direct subtypes in the same compilation unit.
fn populate_implicit_sealed_permits(table: &mut SymbolTable) {
    let mut implicit_map: AHashMap<Symbol, Vec<String>> = AHashMap::new();
    let sealed_targets: AHashMap<Symbol, crate::span::FileId> = table
        .class_arena
        .iter()
        .filter(|c| {
            c.source_modifiers.contains(ModifierFlags::SEALED) && c.permitted_subclasses.is_empty()
        })
        .map(|c| (c.internal_name, c.file_id))
        .collect();
    if sealed_targets.is_empty() {
        return;
    }
    for cls in &table.class_arena {
        // JLS §8.1.4 / §15.9.5: local and anonymous classes can never be permitted subtypes of a sealed type.
        if cls
            .internal_name
            .as_str()
            .rsplit_once('$')
            .is_some_and(|(_, tail)| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            continue;
        }
        if let Some(Type::Class(sc)) = cls.super_class.as_ref()
            && sealed_targets.get(&sc.internal_name) == Some(&cls.file_id)
        {
            implicit_map
                .entry(sc.internal_name)
                .or_default()
                .push(cls.internal_name.as_str().to_string());
        }
        for iface in &cls.interfaces {
            if let Type::Class(ic) = iface
                && sealed_targets.get(&ic.internal_name) == Some(&cls.file_id)
            {
                implicit_map
                    .entry(ic.internal_name)
                    .or_default()
                    .push(cls.internal_name.as_str().to_string());
            }
        }
    }
    for (sealed_sym, mut subs) in implicit_map {
        subs.sort();
        subs.dedup();
        if let Some(arc) = table.get_source_class_mut_sym(sealed_sym) {
            Arc::make_mut(arc).permitted_subclasses = subs;
        }
    }
}

/// Post-Phase-2 validation of all `import` declarations across `units` (even when unused!).
///
/// Runs after `symbols.finalize_phase2()` so all source & binary types, inherited nested types,
/// static fields, and static methods are available.
#[expect(
    clippy::too_many_lines,
    reason = "Validates all 5 Java import declaration forms (single, wildcard, single-static, static-wildcard, module)"
)]
pub fn validate_imports<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    type ImportUnitResult = (
        Vec<(crate::span::FileId, String, String)>,
        Vec<(crate::span::FileId, String, String, String)>,
        Vec<(crate::span::FileId, String, String)>,
        Vec<(crate::span::FileId, String, String)>,
        Vec<(crate::span::FileId, String)>,
        DiagnosticBag,
    );

    let validate_one = |unit_ref: &U| -> ImportUnitResult {
        let unit = unit_ref.borrow();
        let mut single_type_updates: Vec<(crate::span::FileId, String, String)> = Vec::new();
        let mut static_owner_updates: Vec<(crate::span::FileId, String, String, String)> =
            Vec::new();
        let mut on_demand_class_updates: Vec<(crate::span::FileId, String, String)> = Vec::new();
        let mut static_on_demand_updates: Vec<(crate::span::FileId, String, String)> = Vec::new();
        let mut poisoned_single_types: Vec<(crate::span::FileId, String)> = Vec::new();
        let mut bag = DiagnosticBag::new();
        let no_modules = table.file_modules.is_empty();
        let unit_pkg = unit
            .package
            .as_ref()
            .map_or_else(String::new, |p| p.name.to_internal());
        // Track canonical internal names for single-type & single-static-type conflict checking (JLS §7.5.1 / §7.5.3).
        let mut seen_single_types: AHashMap<&str, String> = AHashMap::new();
        let mut seen_single_static_types: AHashMap<&str, String> = AHashMap::new();

        for imp in &unit.imports {
            let imported = imp.name.to_internal();
            match imp.kind {
                ImportKind::SingleType => {
                    if let Some(name) = resolve_import_type_path(table, &imported) {
                        if !name.contains('/') {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    "cannot find symbol",
                                )
                                .with_detail(format!("symbol:   class {}", imp.name.to_dotted()))
                                .with_help(
                                    "classes in the unnamed (default) package cannot be imported; move the class into a named package",
                                ),
                            );
                            continue;
                        }
                        if !table.visible_type(unit.file_id, &name, "") {
                            bag.push(table.type_invisibility_diagnostic(
                                unit.file_id,
                                &name,
                                &imp.name.to_dotted(),
                                imp.span,
                            ));
                            continue;
                        }
                        if let Some(last) = imp.name.parts.last() {
                            let simple = last.name.as_str();
                            if seen_single_types
                                .get(simple)
                                .is_some_and(|prev| prev != &name)
                                || seen_single_static_types
                                    .get(simple)
                                    .is_some_and(|prev| prev != &name)
                            {
                                bag.push(Diagnostic::error(
                                    DiagnosticCode::DUPLICATE,
                                    last.span,
                                    format!(
                                        "a type with the same simple name as {simple} is already imported"
                                    ),
                                ));
                            } else {
                                seen_single_types.insert(simple, name.clone());
                            }
                            if table.track_type_uses
                                && let Some(cls) = table.get_source_class(&name)
                            {
                                table.record_type_use(last.span, cls.name_span);
                            }
                            if name != imported {
                                single_type_updates.push((unit.file_id, simple.to_string(), name));
                            }
                        }
                        continue;
                    }
                    if let Some((prefix, simple)) = imported.rsplit_once('/') {
                        poisoned_single_types.push((unit.file_id, simple.to_string()));
                        if let Some(owner_internal) = resolve_import_type_path(table, prefix) {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    "cannot find symbol",
                                )
                                .with_detail(format!("symbol:   class {simple}"))
                                .with_detail(format!(
                                    "location: class {}",
                                    owner_internal.replace(['/', '$'], ".")
                                ))
                                .with_help(
                                    "check the nested class name and verify it is accessible in the enclosing type",
                                ),
                            );
                        } else if table.package_prefix_exists(prefix) {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    "cannot find symbol",
                                )
                                .with_detail(format!("symbol:   class {simple}"))
                                .with_detail(format!(
                                    "location: package {}",
                                    prefix.replace('/', ".")
                                ))
                                .with_help(
                                    "check the class name spelling or verify the dependency is on `--class-path`",
                                ),
                            );
                        } else if let Some(diag) = table.package_invisibility_diagnostic(
                            unit.file_id,
                            prefix,
                            &imp.name.to_dotted(),
                            imp.span,
                        ) {
                            bag.push(diag);
                        } else {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    format!("package {} does not exist", prefix.replace('/', ".")),
                                )
                                .with_help(
                                    "check the package spelling and verify that the library or module is on `--class-path`/`--module-path`",
                                ),
                            );
                        }
                    } else {
                        poisoned_single_types.push((unit.file_id, imported.clone()));
                        bag.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                imp.span,
                                "cannot find symbol",
                            )
                            .with_detail(format!("symbol:   class {imported}"))
                            .with_help(
                                "classes in the unnamed (default) package cannot be imported; move the class into a named package",
                            ),
                        );
                    }
                }
                ImportKind::TypeOnDemand => {
                    let is_source_pkg =
                        Symbol::lookup(&imported).is_some_and(|s| table.has_source_package(s));
                    let is_classpath_pkg = !matches!(
                        table.classpath.package_module(&imported),
                        crate::classpath::ClassModule::NotFound
                    );
                    let resolved_class = resolve_import_type_path(table, &imported);
                    let valid_named_class = resolved_class
                        .as_deref()
                        .filter(|owner| owner.contains('/'));
                    if !(no_modules && is_source_pkg) {
                        if let Some(owner) = valid_named_class {
                            if !table.visible_type(unit.file_id, owner, "") {
                                bag.push(table.type_invisibility_diagnostic(
                                    unit.file_id,
                                    owner,
                                    &imp.name.to_dotted(),
                                    imp.span,
                                ));
                                continue;
                            }
                        } else if !is_source_pkg && !is_classpath_pkg && resolved_class.is_some() {
                            // Matched a class in the unnamed package (e.g. `import Bar.*;`).
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    format!("package {} does not exist", imp.name.to_dotted()),
                                )
                                .with_help(
                                    "classes in the unnamed (default) package cannot be imported; move the class into a named package",
                                ),
                            );
                            continue;
                        } else if let Err(err) =
                            table.check_package_module_access(unit.file_id, &imported)
                        {
                            bag.push(SymbolTable::format_module_access_error(
                                err,
                                &imp.name.to_dotted(),
                                imp.span,
                            ));
                            continue;
                        }
                    }
                    if let Some(owner) = valid_named_class
                        && owner != imported
                    {
                        on_demand_class_updates.push((
                            unit.file_id,
                            imported.clone(),
                            owner.to_string(),
                        ));
                    }
                    let ok = is_source_pkg || is_classpath_pkg || valid_named_class.is_some();
                    if !ok {
                        if let Some(diag) = table.package_invisibility_diagnostic(
                            unit.file_id,
                            &imported,
                            &imp.name.to_dotted(),
                            imp.span,
                        ) {
                            bag.push(diag);
                        } else {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    format!("package {} does not exist", imp.name.to_dotted()),
                                )
                                .with_help(
                                    "check the package spelling and verify that the library or module is on `--class-path`/`--module-path`",
                                ),
                            );
                        }
                    }
                }
                ImportKind::SingleStatic => {
                    let Some((owner_raw, member)) = imported.rsplit_once('/') else {
                        continue;
                    };
                    let owner_internal = resolve_import_type_path(table, owner_raw);
                    let Some(owner_cls_name) = owner_internal else {
                        if let Some((pkg_part, cls_part)) = owner_raw.rsplit_once('/')
                            && table.package_prefix_exists(pkg_part)
                        {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    "cannot find symbol",
                                )
                                .with_detail(format!("symbol:   class {cls_part}"))
                                .with_detail(format!(
                                    "location: package {}",
                                    pkg_part.replace('/', ".")
                                ))
                                .with_help(
                                    "check the class name spelling or verify the dependency is on `--class-path`",
                                ),
                            );
                        } else {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    format!("package {} does not exist", owner_raw.replace('/', ".")),
                                )
                                .with_help(
                                    "check the package spelling and verify that the library or module is on `--class-path`/`--module-path`",
                                ),
                            );
                        }
                        continue;
                    };
                    if !owner_cls_name.contains('/') {
                        bag.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                imp.span,
                                "cannot find symbol",
                            )
                            .with_detail(format!("symbol:   class {}", owner_raw.replace('/', ".")))
                            .with_help(
                                "classes in the unnamed (default) package cannot be imported; move the class into a named package",
                            ),
                        );
                        continue;
                    }
                    if !table.visible_type(unit.file_id, &owner_cls_name, "") {
                        bag.push(table.type_invisibility_diagnostic(
                            unit.file_id,
                            &owner_cls_name,
                            &imp.name.to_dotted(),
                            imp.span,
                        ));
                        continue;
                    }
                    if owner_cls_name != owner_raw {
                        static_owner_updates.push((
                            unit.file_id,
                            member.to_string(),
                            owner_raw.to_string(),
                            owner_cls_name.clone(),
                        ));
                    }
                    let owner_ct = ClassType::simple(&owner_cls_name);
                    let has_field = table
                        .lookup_field(&owner_ct, member)
                        .is_some_and(|(f, _)| f.is_static());
                    let has_method = !has_field
                        && table
                            .collect_methods(&owner_ct, member)
                            .iter()
                            .any(|m| m.symbol.is_static());
                    let imported_nested =
                        find_nested_type_in_hierarchy(table, &owner_cls_name, member).filter(
                            |nested| {
                                nested.contains('/')
                                    && is_static_member_type_name(table, nested)
                                    && table.visible_type(unit.file_id, nested, "")
                            },
                        );
                    if let Some(nested) = imported_nested.as_ref()
                        && let Some(last) = imp.name.parts.last()
                    {
                        let simple = last.name.as_str();
                        if seen_single_types
                            .get(simple)
                            .is_some_and(|prev| prev != nested)
                            || seen_single_static_types
                                .get(simple)
                                .is_some_and(|prev| prev != nested)
                        {
                            bag.push(Diagnostic::error(
                                DiagnosticCode::DUPLICATE,
                                last.span,
                                format!(
                                    "a type with the same simple name as {simple} is already imported"
                                ),
                            ));
                        } else {
                            seen_single_static_types.insert(simple, nested.clone());
                        }
                    }
                    if !has_field && !has_method && imported_nested.is_none() {
                        bag.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                imp.span,
                                "cannot find symbol",
                            )
                            .with_detail(format!("symbol:   static {member}"))
                            .with_detail(format!(
                                "location: class {}",
                                owner_cls_name.replace(['/', '$'], ".")
                            ))
                            .with_help(
                                "verify that the member exists, is declared `static`, and is accessible",
                            ),
                        );
                    }
                }
                ImportKind::StaticOnDemand => {
                    let owner_internal = resolve_import_type_path(table, &imported);
                    if let Some(name) = owner_internal {
                        if !name.contains('/') {
                            bag.push(
                                Diagnostic::error(
                                    DiagnosticCode::UNRESOLVED,
                                    imp.span,
                                    "cannot find symbol",
                                )
                                .with_detail(format!("symbol:   class {}", imp.name.to_dotted()))
                                .with_help(
                                    "classes in the unnamed (default) package cannot be imported; move the class into a named package",
                                ),
                            );
                        } else if !table.visible_type(unit.file_id, &name, "") {
                            bag.push(table.type_invisibility_diagnostic(
                                unit.file_id,
                                &name,
                                &imp.name.to_dotted(),
                                imp.span,
                            ));
                        } else if name != imported {
                            static_on_demand_updates.push((unit.file_id, imported, name));
                        }
                    } else {
                        poisoned_single_types.push((unit.file_id, imported));
                        bag.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                imp.span,
                                format!("package {} does not exist", imp.name.to_dotted()),
                            )
                            .with_help(
                                "check the class/package spelling and verify it is on `--class-path`/`--module-path`",
                            ),
                        );
                    }
                }
                ImportKind::Module => {
                    let mod_name = imp.name.to_dotted();
                    let reader = table.file_modules.get(&unit.file_id).map(String::as_str);
                    if table.module_exists(&mod_name)
                        && !reader.map_or_else(
                            || table.classpath.resolved_for_unnamed(&mod_name),
                            |m| table.reads_module(Some(m), &mod_name),
                        )
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::ACCESS,
                            imp.span,
                            format!(
                                "module {} does not read: {mod_name}",
                                reader.unwrap_or("ALL-UNNAMED")
                            ),
                        ));
                    } else if !table.module_exists(&mod_name) {
                        bag.push(
                            Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                imp.span,
                                format!("module not found: {mod_name}"),
                            )
                            .with_help(
                                "verify the module name and ensure it is available on `--module-path` or in the target JDK",
                            ),
                        );
                    }
                }
            }
        }
        // Check single-type and single-static-type imports against top-level declarations in this unit (JLS §7.5.1 / §7.5.3).
        if let CompilationUnitKind::Ordinary(types) = &unit.kind {
            for decl in types {
                if let Some(id) = decl.name() {
                    let simple = id.name.as_str();
                    let decl_internal = if unit_pkg.is_empty() {
                        simple.to_string()
                    } else {
                        format!("{unit_pkg}/{simple}")
                    };
                    if seen_single_types
                        .get(simple)
                        .is_some_and(|imp_name| imp_name != &decl_internal)
                        || seen_single_static_types
                            .get(simple)
                            .is_some_and(|imp_name| imp_name != &decl_internal)
                    {
                        bag.push(Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            id.span,
                            format!("{simple} is already defined in this compilation unit"),
                        ));
                    }
                }
            }
        }
        (
            single_type_updates,
            static_owner_updates,
            on_demand_class_updates,
            static_on_demand_updates,
            poisoned_single_types,
            bag,
        )
    };

    #[cfg(not(target_family = "wasm"))]
    let batches: Vec<ImportUnitResult> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| units.par_iter().map(validate_one).collect())
        } else {
            units.iter().map(validate_one).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let batches: Vec<ImportUnitResult> = units.iter().map(validate_one).collect();

    for (
        single_type_updates,
        static_owner_updates,
        on_demand_class_updates,
        static_on_demand_updates,
        poisoned_single_types,
        bag,
    ) in batches
    {
        diagnostics.extend(bag.into_vec());
        for (fid, simple) in poisoned_single_types {
            if let Some(sc) = table.import_scopes.get_mut(&fid) {
                sc.poisoned_imports.insert(simple);
            }
        }
        for (fid, simple, nested) in single_type_updates {
            if let Some(sc) = table.import_scopes.get_mut(&fid) {
                sc.single_types.insert(simple, nested);
            }
        }
        for (fid, member, old_owner, new_owner) in static_owner_updates {
            if let Some(sc) = table.import_scopes.get_mut(&fid)
                && let Some(pairs) = sc.single_statics.get_mut(&member)
            {
                for (o, _) in pairs {
                    if *o == old_owner {
                        o.clone_from(&new_owner);
                    }
                }
            }
        }
        for (fid, old_owner, new_owner) in on_demand_class_updates {
            if let Some(sc) = table.import_scopes.get_mut(&fid) {
                let mut updated = false;
                for o in &mut sc.on_demand_classes {
                    if *o == old_owner {
                        o.clone_from(&new_owner);
                        updated = true;
                    }
                }
                if !updated && !sc.on_demand_classes.contains(&new_owner) {
                    sc.on_demand_classes.push(new_owner);
                }
            }
        }
        for (fid, old_owner, new_owner) in static_on_demand_updates {
            if let Some(sc) = table.import_scopes.get_mut(&fid) {
                for o in &mut sc.static_on_demand {
                    if *o == old_owner {
                        o.clone_from(&new_owner);
                    }
                }
            }
        }
    }
}

/// Find a nested member type `simple_name` declared in `owner` or any of its superclasses/interfaces.
#[must_use]
pub fn find_nested_type_in_hierarchy(
    table: &SymbolTable,
    owner: &str,
    simple_name: &str,
) -> Option<String> {
    match resolve_nested_type(table, owner, simple_name) {
        TypeNameResolution::Found(name) => Some(name),
        _ => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "BFS hierarchy lookup with fast-path avoiding HashSet allocation for linear hierarchies"
)]
fn resolve_nested_type(table: &SymbolTable, owner: &str, simple_name: &str) -> TypeNameResolution {
    let simple_sym = Symbol::lookup(simple_name);
    let owner_cls = table.get_class(owner);
    if let Some(cls) = owner_cls.as_ref() {
        if let Some(sn_sym) = simple_sym
            && let Some(&nested) = cls.nested_classes.get(&sn_sym)
        {
            return TypeNameResolution::Found(nested.as_str().to_string());
        }
        // Fast path: source classes always record all member types in `nested_classes`,
        // and `java/lang/Object` (or any root class with no supertypes) has no inherited nested types.
        let has_supers = cls.super_class.is_some() || !cls.interfaces.is_empty();
        if !has_supers {
            if !cls.is_source && cls.nested_classes.is_empty() {
                let direct = format!("{owner}${simple_name}");
                if table.class_exists(&direct) {
                    return TypeNameResolution::Found(direct);
                }
            }
            return TypeNameResolution::NotFound;
        }
    } else {
        let direct = format!("{owner}${simple_name}");
        if table.class_exists(&direct) {
            return TypeNameResolution::Found(direct);
        }
        return TypeNameResolution::NotFound;
    }

    let mut queue: smallvec::SmallVec<Symbol, 8> = smallvec::SmallVec::new();
    let owner_sym = if let Some(cls) = owner_cls {
        if !cls.is_source && cls.nested_classes.is_empty() {
            let direct = format!("{owner}${simple_name}");
            if table.class_exists(&direct) {
                return TypeNameResolution::Found(direct);
            }
        }
        if let Some(sc) = cls.super_class.as_ref() {
            let sc_sym = sc.internal_symbol();
            if sc_sym != Symbol::OBJECT {
                queue.push(sc_sym);
            }
        }
        for iface in &cls.interfaces {
            queue.push(iface.internal_symbol());
        }
        Some(cls.internal_name)
    } else {
        None
    };

    if queue.is_empty() {
        return TypeNameResolution::NotFound;
    }

    let mut found = None;
    let mut visited_inline: smallvec::SmallVec<Symbol, 8> = smallvec::SmallVec::new();
    let mut visited_overflow: Option<AHashSet<Symbol>> = None;
    if let Some(osym) = owner_sym {
        visited_inline.push(osym);
    }

    while let Some(cur) = queue.pop() {
        let inserted = if let Some(set) = &mut visited_overflow {
            set.insert(cur)
        } else if visited_inline.contains(&cur) {
            false
        } else if visited_inline.len() < 8 {
            visited_inline.push(cur);
            true
        } else {
            let mut set = AHashSet::with_capacity(16);
            set.extend(visited_inline.iter().copied());
            let ok = set.insert(cur);
            visited_overflow = Some(set);
            ok
        };
        if !inserted {
            continue;
        }
        let Some(cls) = table.get_class_sym(cur) else {
            continue;
        };
        if let Some(sn_sym) = simple_sym
            && let Some(&nested) = cls.nested_classes.get(&sn_sym)
        {
            if is_inherited_nested_accessible(table, owner, nested.as_str()) {
                let name = nested.as_str().to_string();
                if let Some(previous) = found
                    && previous != name
                {
                    return TypeNameResolution::Ambiguous(previous, name);
                }
                found = Some(name);
            }
            // JLS §8.5: this superclass/superinterface declares a member type with `simple_name`,
            // hiding any member type of the same name in its own supertypes (e.g., package-private
            // `WeakHashMap.Entry` hides public `Map.Entry`), so do not walk `cls`'s supertypes.
            continue;
        }
        if !cls.is_source && cls.nested_classes.is_empty() {
            let candidate = format!("{cur}${simple_name}");
            if table.class_exists(&candidate) {
                if is_inherited_nested_accessible(table, owner, &candidate) {
                    if let Some(previous) = found
                        && previous != candidate
                    {
                        return TypeNameResolution::Ambiguous(previous, candidate);
                    }
                    found = Some(candidate);
                }
                continue;
            }
        }
        if let Some(sc) = cls.super_class.as_ref() {
            let sc_sym = sc.internal_symbol();
            if sc_sym != Symbol::OBJECT {
                queue.push(sc_sym);
            }
        }
        for iface in &cls.interfaces {
            queue.push(iface.internal_symbol());
        }
    }
    found.map_or(TypeNameResolution::NotFound, TypeNameResolution::Found)
}

/// JLS §6.5.5.2 / §8.2 / §8.5: an inherited member type from a superclass/superinterface is
/// inherited by `caller_class` only if it is `public`, `protected`, or package-private along a
/// same-package inheritance chain (`private` member types are never inherited, even in the same nest).
fn is_inherited_nested_accessible(
    table: &SymbolTable,
    caller_class: &str,
    nested_internal: &str,
) -> bool {
    if caller_class.is_empty() {
        return true;
    }
    let Some(nested) = table.get_class(nested_internal) else {
        return true;
    };
    let mods = nested.source_modifiers;
    if mods.contains(ModifierFlags::PRIVATE) {
        return false;
    }
    if mods.contains(ModifierFlags::PUBLIC) || mods.contains(ModifierFlags::PROTECTED) {
        return true;
    }
    let Some(declaring_owner) = nested.enclosing_class else {
        let caller_pkg = caller_class.rsplit_once('/').map_or("", |(p, _)| p);
        return caller_pkg == nested.package;
    };
    table.inherits_package_member(Symbol::intern(caller_class), declaring_owner)
}

fn is_inherited_nested_accessible_via_super(
    table: &SymbolTable,
    caller_class: &str,
    direct_super: Symbol,
    nested_internal: &str,
) -> bool {
    if caller_class.is_empty() {
        return true;
    }
    let Some(nested) = table.get_class(nested_internal) else {
        return true;
    };
    let mods = nested.source_modifiers;
    if mods.contains(ModifierFlags::PRIVATE) {
        return false;
    }
    if mods.contains(ModifierFlags::PUBLIC) || mods.contains(ModifierFlags::PROTECTED) {
        return true;
    }
    let caller_pkg = caller_class.rsplit_once('/').map_or("", |(p, _)| p);
    if caller_pkg != nested.package {
        return false;
    }
    let Some(declaring_owner) = nested.enclosing_class else {
        return true;
    };
    table.inherits_package_member(direct_super, declaring_owner)
}

/// Given a slash-separated path like `"java/util/Map/Entry"`, find the split between package and
/// nested `$` classes that actually exists (yielding `"java/util/Map$Entry"`).
#[must_use]
pub fn resolve_dotted_to_internal(table: &SymbolTable, slash_path: &str) -> Option<String> {
    if table.class_exists(slash_path) {
        return Some(slash_path.to_string());
    }
    if !slash_path.contains('/') {
        return None;
    }
    let mut candidate = slash_path.to_owned();
    for (idx, _) in slash_path.rmatch_indices('/') {
        candidate.replace_range(idx..=idx, "$");
        if table.class_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Zero-allocation-on-hit in-place variant of [`resolve_dotted_to_internal`].
/// Returns `true` if `slash_path` resolved to an existing class (mutating it in place when `$`
/// nested-class separators were needed), or `false` if no such class exists.
fn resolve_dotted_in_place(table: &SymbolTable, slash_path: &mut String) -> bool {
    if table.class_exists(slash_path) {
        return true;
    }
    if !slash_path.contains('/') {
        return false;
    }
    let mut candidate = slash_path.clone();
    for (idx, _) in slash_path.rmatch_indices('/') {
        candidate.replace_range(idx..=idx, "$");
        if table.class_exists(&candidate) {
            *slash_path = candidate;
            return true;
        }
    }
    false
}

// A local or anonymous class can see the locals and types in scope at its
// declaration, before the fields of its enclosing class. Keep a persistent
// stack per unit so siblings share prefixes and leaving a block costs O(1).
#[derive(Default)]
struct ConstantScopes {
    head: Option<usize>,
    bindings: Vec<ConstantBinding>,
    classes: AHashMap<Symbol, usize>,
}

struct ConstantBinding {
    previous: Option<usize>,
    name: Symbol,
    kind: ConstantBindingKind,
}

enum ConstantBindingKind {
    LocalType(Symbol),
    Variable(Option<(ExprId, Option<crate::ast::PrimitiveKind>)>),
}

impl ConstantScopes {
    fn push(&mut self, name: Symbol, kind: ConstantBindingKind) {
        let previous = self.head.replace(self.bindings.len());
        self.bindings.push(ConstantBinding {
            previous,
            name,
            kind,
        });
    }

    fn shadow(&mut self, name: Symbol) {
        self.push(name, ConstantBindingKind::Variable(None));
    }

    fn shadow_pattern(&mut self, pattern: &crate::ast::Pattern) {
        use crate::ast::Pattern;
        match pattern {
            Pattern::Type { name: Some(id), .. } => self.shadow(id.name),
            Pattern::Record { components, .. } => {
                for component in components {
                    self.shadow_pattern(component);
                }
            }
            Pattern::Type { name: None, .. } | Pattern::Unnamed(_) => {}
        }
    }

    // Mirror the pattern scopes used in check.rs. Pattern variables are never
    // constant variables, even when the matched value happens to be constant.
    fn shadow_condition(&mut self, arena: &AstArena, expr: ExprId, matched: bool) {
        use crate::ast::{BinaryOp, InstanceOfCheck, UnaryOp};
        let mut work: smallvec::SmallVec<_, 4> = smallvec::SmallVec::from([(expr, matched)]);
        while let Some((id, positive)) = work.pop() {
            match &arena.expr(id).kind {
                ExprKind::Paren(inner) => work.push((*inner, positive)),
                ExprKind::Unary {
                    op: UnaryOp::LogNot,
                    expr,
                } => work.push((*expr, !positive)),
                ExprKind::Binary { op, left, right }
                    if matches!(
                        (op, positive),
                        (BinaryOp::LogAnd, true) | (BinaryOp::LogOr, false)
                    ) =>
                {
                    work.push((*right, positive));
                    work.push((*left, positive));
                }
                ExprKind::InstanceOf(io) if positive => {
                    if let InstanceOfCheck::Pattern(pattern) = &io.check {
                        self.shadow_pattern(pattern);
                    }
                }
                _ => {}
            }
        }
    }

    fn shadow_labels(&mut self, arm: &crate::ast::SwitchArm) {
        for label in &arm.labels {
            if let crate::ast::SwitchLabel::Pattern(pattern) = label {
                self.shadow_pattern(pattern);
            }
        }
    }

    fn declare(&mut self, decl: &crate::ast::LocalVarDecl, var: &crate::ast::VarDeclarator) {
        let initializer = var.init.and_then(|init| {
            if !decl.modifiers.flags.contains(ModifierFlags::FINAL) || var.extra_dims != 0 {
                return None;
            }
            match &decl.ty {
                TypeRef::Primitive { kind, .. } => Some((init, Some(*kind))),
                TypeRef::Var(_) => Some((init, None)),
                TypeRef::Named { segments, .. }
                    if segments.last().is_some_and(|s| s.name.name == "String") =>
                {
                    Some((init, None))
                }
                _ => None,
            }
        });
        self.push(var.name.name, ConstantBindingKind::Variable(initializer));
    }

    fn find(&self, mut head: Option<usize>, name: &str, type_name: bool) -> Option<usize> {
        while let Some(index) = head {
            let binding = self.bindings.get(index)?;
            if binding.name == name
                && matches!(binding.kind, ConstantBindingKind::LocalType(_)) == type_name
            {
                return Some(index);
            }
            head = binding.previous;
        }
        None
    }
}

#[derive(Default)]
struct StatementFlow {
    has_break: bool,
    has_continue: bool,
    condition_scope: Option<usize>,
}

struct LocalScanCtx<'a> {
    nest_host: Symbol,
    arena: &'a AstArena,
    counters: AHashMap<String, u32>,
    scopes: Vec<AHashMap<Symbol, Type>>,
    constants: ConstantScopes,
    control_stack: Vec<StmtId>,
    flow: AHashMap<StmtId, StatementFlow>,
    in_static: bool,
}

impl<'a> LocalScanCtx<'a> {
    fn new(arena: &'a AstArena) -> Self {
        Self {
            nest_host: Symbol::EMPTY,
            arena,
            counters: AHashMap::new(),
            scopes: Vec::new(),
            constants: ConstantScopes::default(),
            control_stack: Vec::new(),
            flow: AHashMap::new(),
            in_static: false,
        }
    }

    fn record_jump(&mut self, target: Option<Symbol>, is_continue: bool) {
        for &id in self.control_stack.iter().rev() {
            let destination = match (target, self.arena.stmt(id)) {
                (Some(name), Stmt::Labeled { label, stmt, .. }) if name == label.name => {
                    if is_continue {
                        *stmt
                    } else {
                        id
                    }
                }
                (Some(_), _) | (None, Stmt::Labeled { .. }) => continue,
                (None, Stmt::Switch(_)) if is_continue => continue,
                (None, _) => id,
            };
            let flow = self.flow.entry(destination).or_default();
            if is_continue {
                flow.has_continue = true;
            } else {
                flow.has_break = true;
            }
            break;
        }
    }

    fn apply_scopes(&self, tv_scope: &mut AHashMap<Symbol, Type>) {
        for frame in &self.scopes {
            for (&k, v) in frame {
                tv_scope.insert(k, v.clone());
            }
        }
    }
}

type LocalAnonUnitBatch = (
    Vec<ClassSymbol>,
    Vec<((crate::span::FileId, ExprId), String)>,
    Vec<((crate::span::FileId, crate::span::Span), String)>,
    DiagnosticBag,
    ConstantScopes,
);

fn enter_local_and_anon_classes<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    diagnostics: &mut DiagnosticBag,
) -> AHashMap<crate::FileId, ConstantScopes> {
    let scan_one = |unit_ref: &U| -> LocalAnonUnitBatch {
        let unit = unit_ref.borrow();
        let mut new_classes: Vec<ClassSymbol> = Vec::new();
        let mut anon_map: Vec<((crate::span::FileId, ExprId), String)> = Vec::new();
        let mut local_map: Vec<((crate::span::FileId, crate::span::Span), String)> = Vec::new();
        let mut bag = DiagnosticBag::new();
        let pkg = unit
            .package
            .as_ref()
            .map_or_else(String::new, |p| p.name.to_internal());
        let mut counters = LocalScanCtx::new(&unit.arena);
        match &unit.kind {
            CompilationUnitKind::Ordinary(types) => {
                for decl in types {
                    scan_type_decl_for_local_anons(
                        decl,
                        &pkg,
                        None,
                        unit.file_id,
                        table,
                        &mut counters,
                        &mut new_classes,
                        &mut anon_map,
                        &mut local_map,
                        &mut bag,
                    );
                }
            }
            CompilationUnitKind::CompactSourceFile(members) => {
                let file = find_file(files, unit.file_id);
                let cname = file.map_or_else(|| "Main".to_string(), compact_class_name);
                counters.nest_host = Symbol::intern(&cname);
                scan_members_for_local_anons(
                    members,
                    &cname,
                    "",
                    unit.file_id,
                    table,
                    &mut counters,
                    &mut new_classes,
                    &mut anon_map,
                    &mut local_map,
                    &mut bag,
                );
            }
            CompilationUnitKind::Modular(_) => {}
        }
        if counters.constants.classes.is_empty() {
            counters.constants = ConstantScopes::default();
        }
        (new_classes, anon_map, local_map, bag, counters.constants)
    };

    #[cfg(not(target_family = "wasm"))]
    let batches: Vec<LocalAnonUnitBatch> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| units.par_iter().map(scan_one).collect())
        } else {
            units.iter().map(scan_one).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let batches: Vec<LocalAnonUnitBatch> = units.iter().map(scan_one).collect();

    let total_new: usize = batches.iter().map(|b| b.0.len()).sum();
    let total_anons: usize = batches.iter().map(|b| b.1.len()).sum();
    let total_locals: usize = batches.iter().map(|b| b.2.len()).sum();
    table.class_arena.reserve(total_new);
    table.source_class_ids.reserve(total_new);
    table.anon_class_names.reserve(total_anons);
    table.local_class_names.reserve(total_locals);

    let mut constant_scopes = AHashMap::new();
    for (new_classes, anon_map, local_map, bag, constants) in batches {
        if !constants.classes.is_empty()
            && let Some(cls) = new_classes.first()
        {
            constant_scopes.insert(cls.file_id, constants);
        }
        for (k, v) in anon_map {
            table.anon_class_names.insert(k, Symbol::intern(&v));
        }
        for (k, v) in local_map {
            table.local_class_names.insert(k, Symbol::intern(&v));
        }
        for cls in new_classes {
            let _ = table.insert_source_class(cls.internal_name, Arc::new(cls));
        }
        diagnostics.extend(bag.into_vec());
    }
    constant_scopes
}

fn strip_type_vars(scopes: &[AHashMap<Symbol, Type>]) -> Vec<AHashMap<Symbol, Type>> {
    scopes
        .iter()
        .map(|frame| {
            frame
                .iter()
                .filter(|(_, ty)| !matches!(ty, Type::TypeVar(_)))
                .map(|(&k, v)| (k, v.clone()))
                .collect()
        })
        .filter(|frame: &AHashMap<Symbol, Type>| !frame.is_empty())
        .collect()
}

// Named local classes and their member types share the same entry rules.
#[expect(
    clippy::too_many_lines,
    reason = "Populate local records, enums and ordinary classes"
)]
fn populate_local_members(
    cls: &mut ClassSymbol,
    decl: &TypeDecl,
    members: &[MemberDecl],
    arena: &AstArena,
    tv_scope: &AHashMap<Symbol, Type>,
    table: &SymbolTable,
    diagnostics: &mut DiagnosticBag,
) {
    let local_sym = cls.internal_name;
    let local_name = local_sym.as_str();
    let file_id = cls.file_id;
    for m in members {
        if let MemberDecl::Type(nested) = m
            && let Some(nid) = nested.name()
        {
            cls.nested_classes.insert(
                nid.name,
                Symbol::intern(&format!("{local_name}${}", nid.name)),
            );
        }
    }
    if let TypeDecl::Record(rd) = decl {
        let mut comp_types = Vec::with_capacity(rd.components.len());
        let mut comp_names = Vec::with_capacity(rd.components.len());
        for comp in &rd.components {
            let mut ty =
                resolve_type_ref(&comp.ty, local_name, file_id, tv_scope, table, diagnostics);
            if comp.is_varargs {
                ty = Type::Array(Arc::new(ty));
            }
            cls.record_components.push(RecordCompSymbol {
                annotations: comp.annotations.clone(),
                name: comp.name.name.as_str().to_string(),
                ty: ty.clone(),
                span: comp.name.span,
            });
            cls.fields.push(FieldSymbol {
                owner: local_sym,
                name: comp.name.name,
                ty: ty.clone(),
                access_flags: 0x0002 | 0x0010,
                const_value: None,
                deprecated: false,
                has_initializer: false,
                has_native_annotation: false,
                span: comp.name.span,
            });
            comp_types.push(ty);
            comp_names.push(comp.name.name.as_str().to_string());
        }
        populate_members(cls, members, arena, file_id, tv_scope, table, diagnostics);
        complete_record_members(
            cls,
            members,
            comp_types,
            comp_names,
            rd.components.last().is_some_and(|c| c.is_varargs),
        );
    } else if let TypeDecl::Enum(ed) = decl {
        // Populate local enum constants as `public static final` fields plus `values()`/`valueOf(String)`.
        let self_ty = Type::class_sym(local_sym);
        let mut seen_consts: AHashMap<Symbol, crate::span::Span> = AHashMap::new();
        for c in &ed.constants {
            if c.body.is_none() {
                cls.enum_has_bodyless_constant = true;
            }
            if c.name.name != "<error>"
                && let Some(prev_span) = seen_consts.insert(c.name.name, c.name.span)
            {
                let mut diag = Diagnostic::error(
                    DiagnosticCode::DUPLICATE,
                    c.name.span,
                    format!(
                        "variable {} is already defined in enum {}",
                        c.name.name, cls.simple_name
                    ),
                )
                .with_help("rename or remove the duplicate enum constant");
                if !prev_span.file.is_synthetic() {
                    diag = diag.with_label(Label::secondary(
                        prev_span,
                        format!("previous enum constant `{}` here", c.name.name),
                    ));
                }
                diagnostics.push(diag);
            }
            let deprecated = has_resolved_annotation(
                &c.annotations,
                "Deprecated",
                "java/lang/Deprecated",
                local_name,
                file_id,
                table,
            );
            cls.enum_constants.push(c.name.name.as_str().to_string());
            cls.fields.push(FieldSymbol {
                owner: local_sym,
                name: c.name.name,
                ty: self_ty.clone(),
                access_flags: 0x0001 | 0x0008 | 0x0010 | 0x4000,
                const_value: None,
                deprecated,
                has_initializer: true,
                has_native_annotation: false,
                span: c.name.span,
            });
        }
        let arr_ty = Type::Array(Arc::new(self_ty.clone()));
        cls.methods.push(MethodSymbol {
            owner: local_sym,
            name: Symbol::intern("values"),
            type_params: Vec::new(),
            params: Vec::new(),
            param_names: Vec::new(),
            return_type: arr_ty.clone(),
            throws: Vec::new(),
            access_flags: 0x0001 | 0x0008,
            descriptor: Symbol::intern(&method_descriptor(&[], &arr_ty)),
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            span: ed.name.span,
        });
        cls.methods.push(MethodSymbol {
            owner: local_sym,
            name: Symbol::intern("valueOf"),
            type_params: Vec::new(),
            params: vec![Type::string()],
            param_names: vec!["name".to_string()],
            return_type: self_ty.clone(),
            throws: Vec::new(),
            access_flags: 0x0001 | 0x0008,
            descriptor: Symbol::intern(&method_descriptor(&[Type::string()], &self_ty)),
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            span: ed.name.span,
        });
        populate_members(cls, members, arena, file_id, tv_scope, table, diagnostics);
        ensure_default_constructor(cls);
    } else {
        populate_members(cls, members, arena, file_id, tv_scope, table, diagnostics);
        if cls.kind == ClassKind::Class {
            ensure_default_constructor(cls);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Scans enum constant arguments and anonymous bodies in a static context"
)]
fn scan_enum_constants_for_local_anons(
    d: &EnumDecl,
    internal_name: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let prev_static = counters.in_static;
    let stripped_scopes = strip_type_vars(&counters.scopes);
    let saved_scopes = std::mem::replace(&mut counters.scopes, stripped_scopes);
    counters.in_static = true;
    for c in &d.constants {
        for &arg in &c.args {
            scan_expr_for_local_anons(
                arg,
                internal_name,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        if let Some(body) = c.body.as_ref() {
            let anon_name = next_local_name(counters, table, internal_name, "");
            local_map.push(((file_id, c.span), anon_name.clone()));
            let anon_sym = Symbol::intern(&anon_name);
            let internal_sym = Symbol::intern(internal_name);
            let tv_scope = AHashMap::new();
            let mut cls = ClassSymbol {
                internal_name: anon_sym,
                simple_name: Symbol::EMPTY,
                package: Symbol::intern(pkg),
                enclosing_class: Some(internal_sym),
                nest_host: counters.nest_host,
                kind: ClassKind::Class,
                access_flags: 0x0020 | 0x0010,
                source_modifiers: ModifierFlags::FINAL,
                is_source: true,
                file_id,
                span: c.span,
                name_span: c.name.span,
                type_params: Vec::new(),
                super_class: Some(Type::class_sym(internal_sym)),
                interfaces: Vec::new(),
                permitted_subclasses: Vec::new(),
                fields: Vec::new(),
                methods: Vec::new(),
                record_components: Vec::new(),
                nested_classes: AHashMap::new(),
                enum_constants: Vec::new(),
                enum_has_bodyless_constant: false,
                is_compact_source: false,
                is_in_static_context: true,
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
            for m in body {
                if let MemberDecl::Type(nested) = m
                    && let Some(nid) = nested.name()
                {
                    cls.nested_classes.insert(
                        nid.name,
                        Symbol::intern(&format!("{anon_name}${}", nid.name)),
                    );
                }
            }
            populate_members(
                &mut cls,
                body,
                counters.arena,
                file_id,
                &tv_scope,
                table,
                diagnostics,
            );
            out.push(cls);
            counters.in_static = false;
            scan_members_for_local_anons(
                body,
                &anon_name,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            counters.in_static = true;
        }
    }
    counters.in_static = prev_static;
    counters.scopes = saved_scopes;
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "local/anonymous class discovery context handles enum bodies, nested types, and enclosing type params"
)]
fn scan_type_decl_for_local_anons(
    decl: &TypeDecl,
    pkg: &str,
    enclosing: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let Some(name_ident) = decl.name() else {
        return;
    };
    let internal_name = if let Some(enc) = enclosing {
        format!("{enc}${}", name_ident.name)
    } else if pkg.is_empty() {
        name_ident.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_ident.name)
    };
    if enclosing.is_none() {
        counters.nest_host = Symbol::intern(&internal_name);
    }
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return,
    };
    // Nested member types declared inside a local or anonymous class are not entered in Phase 1;
    // enter them here so references inside the local/anonymous class (e.g. `JSlider.SmartHashtable.LabelUIResource`) resolve!
    if let Some(enc) = enclosing
        && !table.contains_source_class(&internal_name)
        && !out.iter().any(|c| c.internal_name == internal_name)
    {
        // JLS §8.1 / §8.5: nested member type cannot have the same simple name as an enclosing class.
        if name_ident.name != "<error>" {
            let mut cur_enc = Some(Symbol::intern(enc));
            while let Some(esym) = cur_enc {
                let Some(ecls) = table
                    .get_class_sym(esym)
                    .map(|c| (c.simple_name, c.enclosing_class))
                    .or_else(|| {
                        out.iter()
                            .rev()
                            .find(|c| c.internal_name == esym)
                            .map(|c| (c.simple_name, c.enclosing_class))
                    })
                else {
                    break;
                };
                if ecls.0 == name_ident.name {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::DUPLICATE,
                            name_ident.span,
                            format!(
                                "class {} is already defined in {}",
                                name_ident.name,
                                enc.replace(['/', '$'], ".")
                            ),
                        )
                        .with_help(format!(
                            "rename nested type `{}` so it does not match any enclosing type name",
                            name_ident.name
                        )),
                    );
                    break;
                }
                cur_enc = ecls.1;
            }
        }
        let enc_is_iface = table.get_class(enc).is_some_and(|c| c.is_interface())
            || out
                .iter()
                .rev()
                .find(|c| c.internal_name == enc)
                .is_some_and(ClassSymbol::is_interface);
        let raw_kind = match decl {
            TypeDecl::Class(_) => ClassKind::Class,
            TypeDecl::Interface(_) => ClassKind::Interface,
            TypeDecl::Enum(_) => ClassKind::Enum,
            TypeDecl::Record(_) => ClassKind::Record,
            TypeDecl::Annotation(_) => ClassKind::Annotation,
            TypeDecl::Error(_) => return,
        };
        let mut source_modifiers = decl.modifiers().map_or(ModifierFlags::EMPTY, |m| m.flags);
        if enc_is_iface {
            source_modifiers.insert(ModifierFlags::PUBLIC);
            source_modifiers.insert(ModifierFlags::STATIC);
        }
        if matches!(
            raw_kind,
            ClassKind::Interface | ClassKind::Enum | ClassKind::Record | ClassKind::Annotation
        ) {
            source_modifiers.insert(ModifierFlags::STATIC);
        }
        let nested_is_static = source_modifiers.contains(ModifierFlags::STATIC);
        let mut tv_scope = if nested_is_static {
            let mut m = AHashMap::new();
            for frame in &counters.scopes {
                for (&k, v) in frame {
                    if !matches!(v, Type::TypeVar(_)) {
                        m.insert(k, v.clone());
                    }
                }
            }
            m
        } else {
            let mut m = table
                .get_class(enc)
                .map_or_else(AHashMap::new, |c| collect_enclosing_type_vars(table, &c));
            if let Some(oc) = table.get_class(enc) {
                m.extend(crate::sema::env::make_type_var_map(
                    &oc.type_params,
                    oc.internal_name,
                ));
            }
            counters.apply_scopes(&mut m);
            m
        };
        let internal_sym = Symbol::intern(&internal_name);
        tv_scope.insert(name_ident.name, Type::class_sym(internal_sym));
        let (kind, mut access_flags, super_class, interfaces, tps) = match decl {
            TypeDecl::Class(d) => {
                let tps = resolve_type_params(
                    &d.type_params,
                    &internal_name,
                    file_id,
                    &mut tv_scope,
                    table,
                    diagnostics,
                );
                let sc = d.extends.as_ref().map_or_else(Type::object, |e| {
                    resolve_type_ref_full(
                        e,
                        enc,
                        Some(&internal_name),
                        None,
                        file_id,
                        &tv_scope,
                        table,
                        None,
                        out,
                        diagnostics,
                        TypeUseSink::Table,
                    )
                });
                let ifaces = d
                    .implements
                    .iter()
                    .map(|i| {
                        resolve_type_ref_full(
                            i,
                            enc,
                            Some(&internal_name),
                            None,
                            file_id,
                            &tv_scope,
                            table,
                            None,
                            out,
                            diagnostics,
                            TypeUseSink::Table,
                        )
                    })
                    .collect();
                (
                    ClassKind::Class,
                    class_access_flags(source_modifiers, ClassKind::Class),
                    Some(sc),
                    ifaces,
                    tps,
                )
            }
            TypeDecl::Interface(d) => {
                let tps = resolve_type_params(
                    &d.type_params,
                    &internal_name,
                    file_id,
                    &mut tv_scope,
                    table,
                    diagnostics,
                );
                let ifaces = d
                    .extends
                    .iter()
                    .map(|i| {
                        resolve_type_ref_full(
                            i,
                            enc,
                            Some(&internal_name),
                            None,
                            file_id,
                            &tv_scope,
                            table,
                            None,
                            out,
                            diagnostics,
                            TypeUseSink::Table,
                        )
                    })
                    .collect();
                (
                    ClassKind::Interface,
                    class_access_flags(source_modifiers, ClassKind::Interface),
                    Some(Type::object()),
                    ifaces,
                    tps,
                )
            }
            TypeDecl::Enum(d) => {
                let ifaces = d
                    .implements
                    .iter()
                    .map(|i| {
                        resolve_type_ref_full(
                            i,
                            enc,
                            Some(&internal_name),
                            None,
                            file_id,
                            &tv_scope,
                            table,
                            None,
                            out,
                            diagnostics,
                            TypeUseSink::Table,
                        )
                    })
                    .collect();
                let mut flags = class_access_flags(source_modifiers, ClassKind::Enum);
                if !d.constants.iter().any(|c| c.body.is_some())
                    && !source_modifiers.contains(ModifierFlags::ABSTRACT)
                {
                    flags |= 0x0010; // ACC_FINAL
                }
                (
                    ClassKind::Enum,
                    flags,
                    Some(Type::Class(ClassType::parameterized(
                        "java/lang/Enum",
                        vec![TypeArg::Exact(Type::class(&internal_name))],
                    ))),
                    ifaces,
                    Vec::new(),
                )
            }
            TypeDecl::Record(d) => {
                let tps = resolve_type_params(
                    &d.type_params,
                    &internal_name,
                    file_id,
                    &mut tv_scope,
                    table,
                    diagnostics,
                );
                let ifaces = d
                    .implements
                    .iter()
                    .map(|i| {
                        resolve_type_ref_full(
                            i,
                            enc,
                            Some(&internal_name),
                            None,
                            file_id,
                            &tv_scope,
                            table,
                            None,
                            out,
                            diagnostics,
                            TypeUseSink::Table,
                        )
                    })
                    .collect();
                (
                    ClassKind::Record,
                    class_access_flags(source_modifiers, ClassKind::Record),
                    Some(Type::class("java/lang/Record")),
                    ifaces,
                    tps,
                )
            }
            TypeDecl::Annotation(_) => (
                ClassKind::Annotation,
                class_access_flags(source_modifiers, ClassKind::Annotation),
                Some(Type::object()),
                vec![Type::class("java/lang/annotation/Annotation")],
                Vec::new(),
            ),
            TypeDecl::Error(_) => return,
        };
        let _ = &mut access_flags;
        let anns = decl
            .modifiers()
            .map_or(&[][..], |m| m.annotations.as_slice());
        let deprecated = has_resolved_annotation(
            anns,
            "Deprecated",
            "java/lang/Deprecated",
            &internal_name,
            file_id,
            table,
        );
        let has_functional_interface_annotation = has_resolved_annotation(
            anns,
            "FunctionalInterface",
            "java/lang/FunctionalInterface",
            &internal_name,
            file_id,
            table,
        );
        let mut nested_cls = ClassSymbol {
            internal_name: internal_sym,
            simple_name: name_ident.name,
            package: Symbol::intern(pkg),
            enclosing_class: Some(Symbol::intern(enc)),
            nest_host: counters.nest_host,
            kind,
            access_flags,
            source_modifiers,
            is_source: true,
            file_id,
            span: decl.span(),
            name_span: name_ident.span,
            type_params: tps,
            super_class,
            interfaces,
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
            deprecated,
            has_functional_interface_annotation,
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
        populate_local_members(
            &mut nested_cls,
            decl,
            members,
            counters.arena,
            &tv_scope,
            table,
            diagnostics,
        );
        out.push(nested_cls);
    }
    if let TypeDecl::Enum(d) = decl {
        scan_enum_constants_for_local_anons(
            d,
            &internal_name,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        );
    }
    let entered = table.get_class(&internal_name);
    let owner = entered
        .as_deref()
        .or_else(|| out.last().filter(|c| c.internal_name == internal_name));
    let cls_is_static_boundary = enclosing.is_some()
        && owner.is_some_and(|c| {
            c.source_modifiers.contains(ModifierFlags::STATIC)
                || c.is_interface()
                || matches!(
                    c.kind,
                    ClassKind::Enum | ClassKind::Record | ClassKind::Annotation
                )
        });
    let saved_scopes = cls_is_static_boundary.then(|| {
        let stripped = strip_type_vars(&counters.scopes);
        std::mem::replace(&mut counters.scopes, stripped)
    });
    let prev_static = counters.in_static;
    counters.in_static = false;
    let pushed_cls_tps = if let Some(cls) = owner
        && !cls.type_params.is_empty()
    {
        counters.scopes.push(crate::sema::env::make_type_var_map(
            &cls.type_params,
            cls.internal_name,
        ));
        true
    } else {
        false
    };
    scan_members_for_local_anons(
        members,
        &internal_name,
        pkg,
        file_id,
        table,
        counters,
        out,
        anon_map,
        local_map,
        diagnostics,
    );
    if pushed_cls_tps {
        counters.scopes.pop();
    }
    counters.in_static = prev_static;
    if let Some(saved) = saved_scopes {
        counters.scopes = saved;
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "local/anonymous class discovery context handles static/instance fields, initializers, methods, and ctors"
)]
fn scan_members_for_local_anons(
    members: &[MemberDecl],
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let owner_is_interface = table.get_class(owner).is_some_and(|c| c.is_interface())
        || out
            .iter()
            .rev()
            .find(|c| c.internal_name == owner)
            .is_some_and(ClassSymbol::is_interface);
    let enclosing = counters.constants.head.take();
    if let Some(head) = enclosing {
        counters
            .constants
            .classes
            .insert(Symbol::intern(owner), head);
    }
    for member in members {
        let bindings_before = counters.constants.bindings.len();
        let classes_before = counters.constants.classes.len();
        counters.constants.head = None;
        match member {
            MemberDecl::Method(m) if m.body.is_some() => {
                for p in &m.params {
                    counters.constants.shadow(p.name.name);
                }
            }
            MemberDecl::Constructor(c) => {
                for p in &c.params {
                    counters.constants.shadow(p.name.name);
                }
            }
            MemberDecl::CompactConstructor(_) => {
                if let Some(cls) = table.get_class(owner) {
                    for rc in &cls.record_components {
                        counters.constants.shadow(Symbol::intern(&rc.name));
                    }
                } else if let Some(cls) = out.iter().rev().find(|c| c.internal_name == owner) {
                    for rc in &cls.record_components {
                        counters.constants.shadow(Symbol::intern(&rc.name));
                    }
                }
            }
            _ => {}
        }
        match member {
            MemberDecl::Field(f) => {
                let prev_static = counters.in_static;
                let is_static =
                    owner_is_interface || f.modifiers.flags.contains(ModifierFlags::STATIC);
                counters.in_static = is_static;
                let saved_scopes = is_static.then(|| {
                    let stripped = strip_type_vars(&counters.scopes);
                    std::mem::replace(&mut counters.scopes, stripped)
                });
                for d in &f.declarators {
                    if let Some(init) = d.init {
                        scan_expr_for_local_anons(
                            init,
                            owner,
                            pkg,
                            file_id,
                            table,
                            counters,
                            out,
                            anon_map,
                            local_map,
                            diagnostics,
                        );
                    }
                }
                if let Some(saved) = saved_scopes {
                    counters.scopes = saved;
                }
                counters.in_static = prev_static;
            }
            MemberDecl::Initializer {
                is_static, block, ..
            } => {
                let prev_static = counters.in_static;
                counters.in_static = *is_static;
                let saved_scopes = is_static.then(|| {
                    let stripped = strip_type_vars(&counters.scopes);
                    std::mem::replace(&mut counters.scopes, stripped)
                });
                scan_block_for_local_anons(
                    block,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                if let Some(saved) = saved_scopes {
                    counters.scopes = saved;
                }
                counters.in_static = prev_static;
            }
            MemberDecl::Method(m) => {
                if let Some(body) = m.body.as_ref() {
                    let prev_static = counters.in_static;
                    let is_static = m.modifiers.flags.contains(ModifierFlags::STATIC);
                    counters.in_static = is_static;
                    let saved_scopes = is_static.then(|| {
                        let stripped = strip_type_vars(&counters.scopes);
                        std::mem::replace(&mut counters.scopes, stripped)
                    });
                    let pushed_method_tps = !m.type_params.is_empty();
                    if pushed_method_tps {
                        let mut m_tv = if is_static {
                            AHashMap::new()
                        } else {
                            let mut map = table.get_class(owner).map_or_else(AHashMap::new, |c| {
                                collect_enclosing_type_vars(table, &c)
                            });
                            if let Some(oc) = table.get_class(owner) {
                                map.extend(crate::sema::env::make_type_var_map(
                                    &oc.type_params,
                                    oc.internal_name,
                                ));
                            }
                            map
                        };
                        counters.apply_scopes(&mut m_tv);
                        let mut dummy_diags = DiagnosticBag::new();
                        let tps = resolve_method_type_params(
                            &m.type_params,
                            owner,
                            file_id,
                            &mut m_tv,
                            table,
                            &mut dummy_diags,
                        );
                        counters.scopes.push(crate::sema::env::make_type_var_map(
                            &tps,
                            method_scope(owner, &m.type_params).1,
                        ));
                    }
                    scan_block_for_local_anons(
                        body,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                    if pushed_method_tps {
                        counters.scopes.pop();
                    }
                    if let Some(saved) = saved_scopes {
                        counters.scopes = saved;
                    }
                    counters.in_static = prev_static;
                }
            }
            MemberDecl::Constructor(c) => {
                let prev_static = counters.in_static;
                counters.in_static = false;
                let pushed_ctor_tps = !c.type_params.is_empty();
                if pushed_ctor_tps {
                    let mut c_tv = table.get_class(owner).map_or_else(AHashMap::new, |cls| {
                        collect_enclosing_type_vars(table, &cls)
                    });
                    if let Some(oc) = table.get_class(owner) {
                        c_tv.extend(crate::sema::env::make_type_var_map(
                            &oc.type_params,
                            oc.internal_name,
                        ));
                    }
                    counters.apply_scopes(&mut c_tv);
                    let mut dummy_diags = DiagnosticBag::new();
                    let tps = resolve_method_type_params(
                        &c.type_params,
                        owner,
                        file_id,
                        &mut c_tv,
                        table,
                        &mut dummy_diags,
                    );
                    counters.scopes.push(crate::sema::env::make_type_var_map(
                        &tps,
                        method_scope(owner, &c.type_params).1,
                    ));
                }
                scan_block_for_local_anons(
                    &c.body,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                if pushed_ctor_tps {
                    counters.scopes.pop();
                }
                counters.in_static = prev_static;
            }
            MemberDecl::CompactConstructor(cc) => {
                let prev_static = counters.in_static;
                counters.in_static = false;
                scan_block_for_local_anons(
                    &cc.body,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                counters.in_static = prev_static;
            }
            MemberDecl::Type(nested) => {
                scan_type_decl_for_local_anons(
                    nested,
                    pkg,
                    Some(owner),
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            MemberDecl::Empty(_) | MemberDecl::Error(_) => {}
        }
        // Most methods never capture a scope. Reuse their storage immediately.
        if counters.constants.classes.len() == classes_before {
            counters.constants.bindings.truncate(bindings_before);
        }
    }
    counters.constants.head = enclosing;
}

#[expect(
    clippy::too_many_arguments,
    reason = "local/anonymous class discovery context"
)]
fn scan_block_for_local_anons(
    block: &Block,
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let scope = counters.constants.head;
    let has_local_type = counters
        .arena
        .stmt_list(block.stmts)
        .iter()
        .any(|&s| matches!(counters.arena.stmt(s), Stmt::LocalType(_)));
    if has_local_type {
        counters.scopes.push(AHashMap::new());
    }
    for &stmt in counters.arena.stmt_list(block.stmts) {
        scan_stmt_for_local_anons(
            stmt,
            owner,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        );
    }
    if has_local_type {
        counters.scopes.pop();
    }
    counters.constants.head = scope;
}

#[expect(
    clippy::too_many_arguments,
    reason = "Forwards local/anonymous scan state through grow_stack guard"
)]
fn scan_stmt_for_local_anons(
    stmt_id: StmtId,
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let scope = counters.constants.head;
    let stmt = counters.arena.stmt(stmt_id);
    let is_break_target = matches!(
        stmt,
        Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For(_)
            | Stmt::EnhancedFor(_)
            | Stmt::Switch(_)
            | Stmt::Labeled { .. }
    );
    if is_break_target {
        counters.control_stack.push(stmt_id);
    }
    crate::grow_stack(|| {
        scan_stmt_for_local_anons_inner(
            stmt_id,
            owner,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        );
    });
    if is_break_target {
        let _ = counters.control_stack.pop();
        if counters.flow.get(&stmt_id).is_some_and(|f| f.has_break) {
            counters.constants.head = scope;
            return;
        }
    }
    if matches!(
        stmt,
        Stmt::LocalVar(..) | Stmt::LocalType(_) | Stmt::If { .. } | Stmt::Labeled { .. }
    ) {
        return;
    }
    counters.constants.head = scope;
    let condition = match stmt {
        Stmt::While { cond, .. } | Stmt::DoWhile { cond, .. } => Some(*cond),
        Stmt::For(f) => f.cond,
        _ => None,
    };
    if let Some(cond) = condition {
        counters
            .constants
            .shadow_condition(counters.arena, cond, false);
    }
}

// At header time there is no flow table yet. A branch ending in a transfer
// leaves only the opposite outcome of the condition in scope (JLS 6.3.2.2).
fn exits_branch(
    scan: &LocalScanCtx<'_>,
    id: StmtId,
    owner: &str,
    file_id: crate::FileId,
    table: &SymbolTable,
) -> bool {
    use crate::ast::SwitchLabel;
    let arena = scan.arena;
    let flow = scan.flow.get(&id);
    if flow.is_some_and(|f| f.has_break) {
        return false;
    }
    let abrupt = |stmt| exits_branch(scan, stmt, owner, file_id, table);
    let always_true = |cond| {
        let lookup = ConstantLookup {
            arena,
            file_id,
            table,
            scopes: &scan.constants,
            local_values: &std::cell::RefCell::default(),
            dependencies: &std::cell::RefCell::default(),
            visited_locals: std::cell::RefCell::default(),
        };
        let head = flow.and_then(|f| f.condition_scope);
        matches!(
            lookup.evaluate(cond, Symbol::intern(owner), head),
            Some(ConstValue::Bool(true))
        )
    };
    let exits = |stmts| arena.stmt_list(stmts).last().is_some_and(|&s| abrupt(s));
    crate::grow_stack(|| match arena.stmt(id) {
        Stmt::Return { .. }
        | Stmt::Throw { .. }
        | Stmt::Break { .. }
        | Stmt::Continue { .. }
        | Stmt::Yield { .. } => true,
        Stmt::Block(b) => exits(b.stmts),
        Stmt::Synchronized(s) => exits(s.body.stmts),
        Stmt::If {
            then_branch,
            else_branch: Some(other),
            ..
        } => abrupt(*then_branch) && abrupt(*other),
        Stmt::Labeled { stmt, .. } => abrupt(*stmt),
        Stmt::While { cond, .. } => always_true(*cond),
        Stmt::For(f) => f.cond.is_none_or(always_true),
        Stmt::DoWhile { cond, body, .. } => {
            always_true(*cond) || (!flow.is_some_and(|f| f.has_continue) && abrupt(*body))
        }
        Stmt::Switch(sw) => {
            // Pattern and null labels require an exhaustive enhanced switch.
            let exhaustive = sw.arms.iter().flat_map(|a| &a.labels).any(|label| {
                matches!(
                    label,
                    SwitchLabel::Default(_) | SwitchLabel::Null(_) | SwitchLabel::Pattern(_)
                )
            });
            let exits_arm = |arm: &crate::ast::SwitchArm| match &arm.body {
                SwitchArmBody::Expr(_) => false,
                SwitchArmBody::Throw(..) => true,
                SwitchArmBody::Block(b) => exits(b.stmts),
                SwitchArmBody::Stmts(stmts) => exits(*stmts),
            };
            exhaustive
                && if sw.is_rule_style {
                    sw.arms.iter().all(exits_arm)
                } else {
                    sw.arms.last().is_some_and(exits_arm)
                }
        }
        Stmt::Try(t) => {
            t.finally.as_ref().is_some_and(|b| exits(b.stmts))
                || (exits(t.body.stmts) && t.catches.iter().all(|c| exits(c.body.stmts)))
        }
        _ => false,
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Walks all Java statement variants to discover local and anonymous classes in source order"
)]
fn scan_stmt_for_local_anons_inner(
    stmt_id: StmtId,
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    match counters.arena.stmt(stmt_id) {
        Stmt::Block(b) => scan_block_for_local_anons(
            b,
            owner,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        ),
        Stmt::LocalType(decl) => {
            if let Some(name_id) = decl.name() {
                // JLS §13.1 / OpenJDK javac: local class numbering is scoped per `(enclosing_class, simple_name)`.
                let local_name = next_local_name(counters, table, owner, &name_id.name);
                let local_sym = Symbol::intern(&local_name);
                let name_sym = name_id.name;
                local_map.push(((file_id, decl.span()), local_name.clone()));
                counters
                    .constants
                    .push(name_sym, ConstantBindingKind::LocalType(local_sym));
                if let Some(top) = counters.scopes.last_mut() {
                    top.insert(name_sym, Type::class_sym(local_sym));
                }
                let local_is_static_kind = matches!(
                    &**decl,
                    TypeDecl::Interface(_)
                        | TypeDecl::Enum(_)
                        | TypeDecl::Record(_)
                        | TypeDecl::Annotation(_)
                );
                let mut tv_scope = if local_is_static_kind {
                    let mut m = AHashMap::new();
                    for frame in &counters.scopes {
                        for (&k, v) in frame {
                            if !matches!(v, Type::TypeVar(_)) {
                                m.insert(k, v.clone());
                            }
                        }
                    }
                    m
                } else if counters.in_static {
                    let mut m = AHashMap::new();
                    counters.apply_scopes(&mut m);
                    m
                } else {
                    let mut m = table
                        .get_class(owner)
                        .map_or_else(AHashMap::new, |c| collect_enclosing_type_vars(table, &c));
                    if let Some(oc) = table.get_class(owner) {
                        m.extend(crate::sema::env::make_type_var_map(
                            &oc.type_params,
                            oc.internal_name,
                        ));
                    }
                    counters.apply_scopes(&mut m);
                    m
                };
                // Allow the local class to reference itself in its own `implements` / member signatures
                // (e.g. `class ReducingSink implements AccumulatingSink<T, U, ReducingSink>`).
                tv_scope.insert(name_sym, Type::class_sym(local_sym));
                let (kind, access_flags, source_modifiers, super_class, interfaces, tps, members) =
                    match &**decl {
                        TypeDecl::Class(d) => {
                            let tps = resolve_type_params(
                                &d.type_params,
                                &local_name,
                                file_id,
                                &mut tv_scope,
                                table,
                                diagnostics,
                            );
                            let sc = d.extends.as_ref().map_or_else(Type::object, |e| {
                                resolve_type_ref_full(
                                    e,
                                    owner,
                                    Some(&local_name),
                                    Some(local_sym),
                                    file_id,
                                    &tv_scope,
                                    table,
                                    None,
                                    out,
                                    diagnostics,
                                    TypeUseSink::Table,
                                )
                            });
                            let ifaces = d
                                .implements
                                .iter()
                                .map(|i| {
                                    resolve_type_ref_full(
                                        i,
                                        owner,
                                        Some(&local_name),
                                        Some(local_sym),
                                        file_id,
                                        &tv_scope,
                                        table,
                                        None,
                                        out,
                                        diagnostics,
                                        TypeUseSink::Table,
                                    )
                                })
                                .collect();
                            (
                                ClassKind::Class,
                                class_access_flags(d.modifiers.flags, ClassKind::Class),
                                d.modifiers.flags,
                                Some(sc),
                                ifaces,
                                tps,
                                d.members.as_slice(),
                            )
                        }
                        TypeDecl::Record(d) => {
                            let tps = resolve_type_params(
                                &d.type_params,
                                &local_name,
                                file_id,
                                &mut tv_scope,
                                table,
                                diagnostics,
                            );
                            let ifaces = d
                                .implements
                                .iter()
                                .map(|i| {
                                    resolve_type_ref_full(
                                        i,
                                        owner,
                                        Some(&local_name),
                                        Some(local_sym),
                                        file_id,
                                        &tv_scope,
                                        table,
                                        None,
                                        out,
                                        diagnostics,
                                        TypeUseSink::Table,
                                    )
                                })
                                .collect();
                            (
                                ClassKind::Record,
                                class_access_flags(d.modifiers.flags, ClassKind::Record),
                                d.modifiers.flags,
                                Some(Type::class("java/lang/Record")),
                                ifaces,
                                tps,
                                d.members.as_slice(),
                            )
                        }
                        TypeDecl::Interface(d) => {
                            let tps = resolve_type_params(
                                &d.type_params,
                                &local_name,
                                file_id,
                                &mut tv_scope,
                                table,
                                diagnostics,
                            );
                            let ifaces = d
                                .extends
                                .iter()
                                .map(|i| {
                                    resolve_type_ref_full(
                                        i,
                                        owner,
                                        Some(&local_name),
                                        Some(local_sym),
                                        file_id,
                                        &tv_scope,
                                        table,
                                        None,
                                        out,
                                        diagnostics,
                                        TypeUseSink::Table,
                                    )
                                })
                                .collect();
                            (
                                ClassKind::Interface,
                                class_access_flags(d.modifiers.flags, ClassKind::Interface),
                                d.modifiers.flags,
                                Some(Type::object()),
                                ifaces,
                                tps,
                                d.members.as_slice(),
                            )
                        }
                        TypeDecl::Enum(d) => {
                            let ifaces = d
                                .implements
                                .iter()
                                .map(|i| {
                                    resolve_type_ref_full(
                                        i,
                                        owner,
                                        Some(&local_name),
                                        Some(local_sym),
                                        file_id,
                                        &tv_scope,
                                        table,
                                        None,
                                        out,
                                        diagnostics,
                                        TypeUseSink::Table,
                                    )
                                })
                                .collect();
                            let mut flags = class_access_flags(d.modifiers.flags, ClassKind::Enum);
                            if !d.constants.iter().any(|c| c.body.is_some())
                                && !d.modifiers.flags.contains(ModifierFlags::ABSTRACT)
                            {
                                flags |= 0x0010; // ACC_FINAL
                            }
                            (
                                ClassKind::Enum,
                                flags,
                                d.modifiers.flags,
                                Some(Type::Class(ClassType::parameterized(
                                    "java/lang/Enum",
                                    vec![TypeArg::Exact(Type::class(&local_name))],
                                ))),
                                ifaces,
                                Vec::new(),
                                d.members.as_slice(),
                            )
                        }
                        TypeDecl::Annotation(d) => (
                            ClassKind::Annotation,
                            class_access_flags(d.modifiers.flags, ClassKind::Annotation),
                            d.modifiers.flags,
                            Some(Type::object()),
                            vec![Type::class("java/lang/annotation/Annotation")],
                            Vec::new(),
                            d.members.as_slice(),
                        ),
                        TypeDecl::Error(_) => return,
                    };
                let anns = decl
                    .modifiers()
                    .map_or(&[][..], |m| m.annotations.as_slice());
                let deprecated = has_resolved_annotation(
                    anns,
                    "Deprecated",
                    "java/lang/Deprecated",
                    &local_name,
                    file_id,
                    table,
                );
                let has_functional_interface_annotation = has_resolved_annotation(
                    anns,
                    "FunctionalInterface",
                    "java/lang/FunctionalInterface",
                    &local_name,
                    file_id,
                    table,
                );
                let mut cls = ClassSymbol {
                    internal_name: local_sym,
                    simple_name: name_sym,
                    package: Symbol::intern(pkg),
                    enclosing_class: Some(Symbol::intern(owner)),
                    nest_host: counters.nest_host,
                    kind,
                    access_flags,
                    source_modifiers,
                    is_source: true,
                    file_id,
                    span: decl.span(),
                    name_span: name_id.span,
                    type_params: tps,
                    super_class,
                    interfaces,
                    permitted_subclasses: Vec::new(),
                    fields: Vec::new(),
                    methods: Vec::new(),
                    record_components: Vec::new(),
                    nested_classes: AHashMap::new(),
                    enum_constants: Vec::new(),
                    enum_has_bodyless_constant: false,
                    is_compact_source: false,
                    is_in_static_context: counters.in_static || local_is_static_kind,
                    is_diamond_anon: false,
                    deprecated,
                    has_functional_interface_annotation,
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
                populate_local_members(
                    &mut cls,
                    decl,
                    members,
                    counters.arena,
                    &tv_scope,
                    table,
                    diagnostics,
                );
                // The batch is published only after scanning this unit. Make the
                // local class's type variables visible to its nested members now.
                let generic = !cls.type_params.is_empty();
                let saved_scopes = local_is_static_kind.then(|| {
                    let stripped = strip_type_vars(&counters.scopes);
                    std::mem::replace(&mut counters.scopes, stripped)
                });
                if generic {
                    counters.scopes.push(crate::sema::env::make_type_var_map(
                        &cls.type_params,
                        cls.internal_name,
                    ));
                }
                out.push(cls);
                let prev_static = counters.in_static;
                counters.in_static = false;
                if let TypeDecl::Enum(d) = &**decl {
                    scan_enum_constants_for_local_anons(
                        d,
                        &local_name,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                }
                scan_members_for_local_anons(
                    members,
                    &local_name,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                counters.in_static = prev_static;
                if generic {
                    counters.scopes.pop();
                }
                if let Some(saved) = saved_scopes {
                    counters.scopes = saved;
                }
            }
        }
        Stmt::LocalVar(id, _) => {
            let decl = counters.arena.local_var(*id);
            for d in &decl.declarators {
                counters.constants.declare(decl, d);
                if let Some(init) = d.init {
                    scan_expr_for_local_anons(
                        init,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                }
            }
        }
        Stmt::Expr(e, _)
        | Stmt::Throw { value: e, .. }
        | Stmt::Yield { value: e, .. }
        | Stmt::Return { value: Some(e), .. } => {
            scan_expr_for_local_anons(
                *e,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        Stmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            scan_expr_for_local_anons(
                *cond,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            let before = counters.constants.head;
            counters
                .constants
                .shadow_condition(counters.arena, *cond, true);
            let when_true = counters.constants.head;
            scan_stmt_for_local_anons(
                *then_branch,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            counters.constants.head = before;
            counters
                .constants
                .shadow_condition(counters.arena, *cond, false);
            let when_false = counters.constants.head;
            if let Some(eb) = *else_branch {
                scan_stmt_for_local_anons(
                    eb,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            let exits = |s| exits_branch(counters, s, owner, file_id, table);
            counters.constants.head = if when_false != before && exits(*then_branch) {
                when_false
            } else if when_true != before && else_branch.is_some_and(exits) {
                when_true
            } else {
                before
            };
        }
        Stmt::Break { label, .. } => counters.record_jump(label.as_ref().map(|l| l.name), false),
        Stmt::Continue { label, .. } => counters.record_jump(label.as_ref().map(|l| l.name), true),
        Stmt::While { cond, body, .. } | Stmt::DoWhile { body, cond, .. } => {
            counters.flow.entry(stmt_id).or_default().condition_scope = counters.constants.head;
            scan_expr_for_local_anons(
                *cond,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            if matches!(counters.arena.stmt(stmt_id), Stmt::While { .. }) {
                counters
                    .constants
                    .shadow_condition(counters.arena, *cond, true);
            }
            scan_stmt_for_local_anons(
                *body,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        Stmt::For(f) => {
            if let Some(ForInit::LocalVar(v)) = &f.init {
                for d in &v.declarators {
                    counters.constants.declare(v, d);
                    if let Some(i) = d.init {
                        scan_expr_for_local_anons(
                            i,
                            owner,
                            pkg,
                            file_id,
                            table,
                            counters,
                            out,
                            anon_map,
                            local_map,
                            diagnostics,
                        );
                    }
                }
            } else if let Some(ForInit::Exprs(es)) = &f.init {
                for &e in counters.arena.expr_list(*es) {
                    scan_expr_for_local_anons(
                        e,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                }
            }
            if let Some(c) = f.cond {
                counters.flow.entry(stmt_id).or_default().condition_scope = counters.constants.head;
                scan_expr_for_local_anons(
                    c,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                counters.constants.shadow_condition(counters.arena, c, true);
            }
            for &u in counters.arena.expr_list(f.update) {
                scan_expr_for_local_anons(
                    u,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            scan_stmt_for_local_anons(
                f.body,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        Stmt::EnhancedFor(ef) => {
            scan_expr_for_local_anons(
                ef.iterable,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            counters.constants.shadow(ef.name.name);
            scan_stmt_for_local_anons(
                ef.body,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        Stmt::Switch(sw) => {
            scan_expr_for_local_anons(
                sw.selector,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            for arm in &sw.arms {
                let before = counters.constants.head;
                counters.constants.shadow_labels(arm);
                if let Some(g) = arm.guard {
                    scan_expr_for_local_anons(
                        g,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                    counters.constants.shadow_condition(counters.arena, g, true);
                }
                let has_patterns = counters.constants.head != before;
                match &arm.body {
                    SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                        scan_expr_for_local_anons(
                            *e,
                            owner,
                            pkg,
                            file_id,
                            table,
                            counters,
                            out,
                            anon_map,
                            local_map,
                            diagnostics,
                        );
                    }
                    SwitchArmBody::Block(b) => scan_block_for_local_anons(
                        b,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    ),
                    SwitchArmBody::Stmts(ss) => {
                        for &s in counters.arena.stmt_list(*ss) {
                            scan_stmt_for_local_anons(
                                s,
                                owner,
                                pkg,
                                file_id,
                                table,
                                counters,
                                out,
                                anon_map,
                                local_map,
                                diagnostics,
                            );
                        }
                    }
                }
                if has_patterns {
                    counters.constants.head = before;
                }
            }
        }
        Stmt::Try(t) => {
            let scope = counters.constants.head;
            for r in &t.resources {
                if let TryResource::VarDecl { name, .. } = r {
                    counters.constants.shadow(name.name);
                }
                match r {
                    TryResource::VarDecl { init, .. } | TryResource::Expr(init) => {
                        scan_expr_for_local_anons(
                            *init,
                            owner,
                            pkg,
                            file_id,
                            table,
                            counters,
                            out,
                            anon_map,
                            local_map,
                            diagnostics,
                        );
                    }
                }
            }
            scan_block_for_local_anons(
                &t.body,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            counters.constants.head = scope;
            for c in &t.catches {
                counters.constants.shadow(c.name.name);
                scan_block_for_local_anons(
                    &c.body,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                counters.constants.head = scope;
            }
            if let Some(fin) = &t.finally {
                scan_block_for_local_anons(
                    fin,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
        }
        Stmt::Synchronized(s) => {
            scan_expr_for_local_anons(
                s.expr,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            scan_block_for_local_anons(
                &s.body,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        Stmt::Assert { cond, message, .. } => {
            scan_expr_for_local_anons(
                *cond,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            if let Some(m) = *message {
                scan_expr_for_local_anons(
                    m,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
        }
        Stmt::Labeled { stmt: inner, .. } => scan_stmt_for_local_anons(
            *inner,
            owner,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        ),
        Stmt::ExplicitConstructorCall(c) => {
            if let Some(q) = c.qualifier {
                scan_expr_for_local_anons(
                    q,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            for &a in counters.arena.expr_list(c.args) {
                scan_expr_for_local_anons(
                    a,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
        }
        _ => {}
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Forwards local/anonymous scan state through grow_stack guard"
)]
fn scan_expr_for_local_anons(
    expr_id: ExprId,
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let scope = counters.constants.head;
    if let ExprKind::Lambda(lam) = &counters.arena.expr(expr_id).kind {
        use crate::ast::LambdaParams;
        match &lam.params {
            LambdaParams::SingleInferred(p) => counters.constants.shadow(p.name),
            LambdaParams::Inferred(params) => {
                for p in params {
                    counters.constants.shadow(p.name);
                }
            }
            LambdaParams::Typed(params) => {
                for p in params {
                    counters.constants.shadow(p.name.name);
                }
            }
        }
    }
    crate::grow_stack(|| {
        scan_expr_for_local_anons_inner(
            expr_id,
            owner,
            pkg,
            file_id,
            table,
            counters,
            out,
            anon_map,
            local_map,
            diagnostics,
        );
    });
    counters.constants.head = scope;
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Walks all Java expression variants to discover anonymous classes in source order"
)]
fn scan_expr_for_local_anons_inner(
    expr_id: ExprId,
    owner: &str,
    pkg: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    counters: &mut LocalScanCtx<'_>,
    out: &mut Vec<ClassSymbol>,
    anon_map: &mut Vec<((crate::span::FileId, ExprId), String)>,
    local_map: &mut Vec<((crate::span::FileId, crate::span::Span), String)>,
    diagnostics: &mut DiagnosticBag,
) {
    let expr = counters.arena.expr(expr_id);
    match &expr.kind {
        ExprKind::NewClass(nc) => {
            if let Some(q) = nc.qualifier {
                scan_expr_for_local_anons(
                    q,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            for &a in counters.arena.expr_list(nc.args) {
                scan_expr_for_local_anons(
                    a,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            if let Some(body) = &nc.anonymous_body {
                let anon_name = next_local_name(counters, table, owner, "");
                anon_map.push(((file_id, expr.id), anon_name.clone()));
                let mut tv_scope = if counters.in_static {
                    AHashMap::new()
                } else {
                    let mut m = table
                        .get_class(owner)
                        .map_or_else(AHashMap::new, |c| collect_enclosing_type_vars(table, &c));
                    if let Some(oc) = table.get_class(owner) {
                        m.extend(crate::sema::env::make_type_var_map(
                            &oc.type_params,
                            oc.internal_name,
                        ));
                    }
                    m
                };
                counters.apply_scopes(&mut tv_scope);
                let mut dummy_diags = DiagnosticBag::new();
                // In q.new Inner() the qualifier selects Inner. Its type is
                // only available during body attribution.
                let base_ty = if nc.qualifier.is_some() {
                    Type::Error
                } else {
                    // A nested anonymous class can extend a member inherited by
                    // its still-unregistered enclosing anonymous or local class.
                    let owner_ctx = out
                        .iter()
                        .rev()
                        .find(|cls| cls.internal_name == owner)
                        .and_then(|cls| build_unregistered_self(cls, table));
                    resolve_type_ref_full(
                        &nc.ty,
                        owner,
                        None,
                        None,
                        file_id,
                        &tv_scope,
                        table,
                        owner_ctx.as_ref(),
                        out,
                        &mut dummy_diags,
                        TypeUseSink::Table,
                    )
                };
                let base_is_iface = table
                    .get_class_sym(base_ty.internal_symbol())
                    .is_some_and(|c| c.is_interface())
                    || out
                        .iter()
                        .rev()
                        .find(|c| c.internal_name == base_ty.internal_symbol())
                        .is_some_and(ClassSymbol::is_interface);
                let (super_class, interfaces) = if base_is_iface {
                    (Some(Type::object()), vec![base_ty])
                } else {
                    (Some(base_ty), Vec::new())
                };
                let is_diamond_anon = matches!(
                    &nc.ty,
                    TypeRef::Named { segments, .. }
                        if segments.last().is_some_and(|s| s.type_args.as_ref().is_some_and(Vec::is_empty))
                );
                let anon_sym = Symbol::intern(&anon_name);
                let mut cls = ClassSymbol {
                    internal_name: anon_sym,
                    simple_name: Symbol::EMPTY,
                    package: Symbol::intern(pkg),
                    enclosing_class: Some(Symbol::intern(owner)),
                    nest_host: counters.nest_host,
                    kind: ClassKind::Class,
                    access_flags: 0x0020,
                    source_modifiers: ModifierFlags::EMPTY,
                    is_source: true,
                    file_id,
                    span: expr.span,
                    name_span: expr.span,
                    type_params: Vec::new(),
                    super_class,
                    interfaces,
                    permitted_subclasses: Vec::new(),
                    fields: Vec::new(),
                    methods: Vec::new(),
                    record_components: Vec::new(),
                    nested_classes: AHashMap::new(),
                    enum_constants: Vec::new(),
                    enum_has_bodyless_constant: false,
                    is_compact_source: false,
                    is_in_static_context: counters.in_static,
                    is_diamond_anon,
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
                for m in body {
                    if let MemberDecl::Type(nested) = m
                        && let Some(nid) = nested.name()
                    {
                        cls.nested_classes.insert(
                            nid.name,
                            Symbol::intern(&format!("{anon_name}${}", nid.name)),
                        );
                    }
                }
                populate_members(
                    &mut cls,
                    body,
                    counters.arena,
                    file_id,
                    &tv_scope,
                    table,
                    diagnostics,
                );
                out.push(cls);
                let prev_static = counters.in_static;
                counters.in_static = false;
                scan_members_for_local_anons(
                    body,
                    &anon_name,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                counters.in_static = prev_static;
            }
        }
        ExprKind::Paren(e)
        | ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::FieldAccess { receiver: e, .. } => {
            scan_expr_for_local_anons(
                *e,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        ExprKind::InstanceOf(io) => {
            scan_expr_for_local_anons(
                io.expr,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        ExprKind::Binary { op, .. }
            if matches!(
                op,
                crate::ast::BinaryOp::LogAnd | crate::ast::BinaryOp::LogOr
            ) =>
        {
            // Extend the scope one operand at a time. Rescanning the entire
            // left prefix for each right operand would cost quadratic work.
            let mut terms = smallvec::SmallVec::<ExprId, 4>::new();
            let mut current = expr_id;
            while let ExprKind::Binary {
                op: next,
                left,
                right,
            } = &counters.arena.expr(current).kind
                && next == op
            {
                terms.push(*right);
                current = *left;
            }
            terms.push(current);
            let positive = *op == crate::ast::BinaryOp::LogAnd;
            while let Some(term) = terms.pop() {
                scan_expr_for_local_anons(
                    term,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
                if !terms.is_empty() {
                    counters
                        .constants
                        .shadow_condition(counters.arena, term, positive);
                }
            }
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::Assign {
            target: left,
            value: right,
            ..
        }
        | ExprKind::ArrayAccess {
            array: left,
            index: right,
        } => {
            scan_expr_for_local_anons(
                *left,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            scan_expr_for_local_anons(
                *right,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            scan_expr_for_local_anons(
                *cond,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            let before = counters.constants.head;
            counters
                .constants
                .shadow_condition(counters.arena, *cond, true);
            scan_expr_for_local_anons(
                *then_expr,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            counters.constants.head = before;
            counters
                .constants
                .shadow_condition(counters.arena, *cond, false);
            scan_expr_for_local_anons(
                *else_expr,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
        }
        ExprKind::MethodCall(id) => {
            let mc = counters.arena.method_call(*id);
            if let Some(r) = mc.receiver {
                scan_expr_for_local_anons(
                    r,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            for &a in counters.arena.expr_list(mc.args) {
                scan_expr_for_local_anons(
                    a,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
        }
        ExprKind::NewArray(na) => {
            for &d in na.dims.iter().flatten() {
                scan_expr_for_local_anons(
                    d,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
            if let Some(init) = &na.initializer {
                for &el in counters.arena.expr_list(init.elements) {
                    scan_expr_for_local_anons(
                        el,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                }
            }
        }
        ExprKind::ArrayInit(init) => {
            for &el in counters.arena.expr_list(init.elements) {
                scan_expr_for_local_anons(
                    el,
                    owner,
                    pkg,
                    file_id,
                    table,
                    counters,
                    out,
                    anon_map,
                    local_map,
                    diagnostics,
                );
            }
        }
        ExprKind::Lambda(lam) => match &lam.body {
            LambdaBody::Expr(e) => scan_expr_for_local_anons(
                *e,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            ),
            LambdaBody::Block(b) => scan_block_for_local_anons(
                b,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            ),
        },
        ExprKind::Switch(sw) => {
            scan_expr_for_local_anons(
                sw.selector,
                owner,
                pkg,
                file_id,
                table,
                counters,
                out,
                anon_map,
                local_map,
                diagnostics,
            );
            for arm in &sw.arms {
                let before = counters.constants.head;
                counters.constants.shadow_labels(arm);
                if let Some(g) = arm.guard {
                    scan_expr_for_local_anons(
                        g,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    );
                    counters.constants.shadow_condition(counters.arena, g, true);
                }
                let has_patterns = counters.constants.head != before;
                match &arm.body {
                    SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                        scan_expr_for_local_anons(
                            *e,
                            owner,
                            pkg,
                            file_id,
                            table,
                            counters,
                            out,
                            anon_map,
                            local_map,
                            diagnostics,
                        );
                    }
                    SwitchArmBody::Block(b) => scan_block_for_local_anons(
                        b,
                        owner,
                        pkg,
                        file_id,
                        table,
                        counters,
                        out,
                        anon_map,
                        local_map,
                        diagnostics,
                    ),
                    SwitchArmBody::Stmts(ss) => {
                        for &s in counters.arena.stmt_list(*ss) {
                            scan_stmt_for_local_anons(
                                s,
                                owner,
                                pkg,
                                file_id,
                                table,
                                counters,
                                out,
                                anon_map,
                                local_map,
                                diagnostics,
                            );
                        }
                    }
                }
                if has_patterns {
                    counters.constants.head = before;
                }
            }
        }
        _ => {}
    }
}

fn next_local_name(
    counters: &mut LocalScanCtx<'_>,
    table: &SymbolTable,
    owner: &str,
    simple: &str,
) -> String {
    let counter = counters
        .counters
        .entry(format!("{owner}#{simple}"))
        .or_default();
    loop {
        *counter += 1;
        let name = format!("{owner}${counter}{simple}");
        if !table.contains_source_class(&name) {
            return name;
        }
    }
}

#[cfg(test)]
thread_local! {
    static CONST_EVALUATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CONST_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn syntax_review_r3_forward_constant_work() {
    use std::fmt::Write;
    let mut source = String::from("class T { static final int BASE=1, SUM=0");
    for i in 0..128 {
        write!(source, "+T.A{i}").expect("append term");
    }
    for i in 0..128 {
        write!(source, ", A{i}=T.BASE").expect("append field");
    }
    source.push_str("; }");
    let file = crate::FileId(0);
    let version = crate::SourceVersion::Java25;
    let mut bag = DiagnosticBag::new();
    let tokens = crate::lexer::lex(file, &source, version, &mut bag);
    let units = [crate::parser::parse(
        file, &source, &tokens, version, &mut bag,
    )];
    let files = [SourceFile::new(file, "T.java", source)];
    let mut table = SymbolTable::new(Arc::new(crate::ClassPathIndex::empty()));
    enter_types(&units, &files, &mut table, &mut bag);
    CONST_LOOKUPS.set(0);
    resolve_headers(&units, &files, &mut table, &mut bag);
    let field = table
        .get_source_class("T")
        .and_then(|c| c.find_field(Symbol::intern("SUM")))
        .expect("sum");
    assert_eq!(field.const_value, Some(ConstValue::Int(128)));
    let count = CONST_LOOKUPS.get();
    assert!((1..=4 * 128).contains(&count), "{count} constant lookups");
}

#[test]
fn syntax_review_linear_constant_chain() {
    use std::fmt::Write;
    let mut source = String::from("class T { static final int c0=1");
    for i in 1..128 {
        write!(source, ", c{i}=c{}+1", i - 1).expect("append field");
    }
    source.push_str("; }");
    let file = crate::FileId(0);
    let version = crate::SourceVersion::Java25;
    let mut bag = DiagnosticBag::new();
    let tokens = crate::lexer::lex(file, &source, version, &mut bag);
    let units = [crate::parser::parse(
        file, &source, &tokens, version, &mut bag,
    )];
    let files = [SourceFile::new(file, "T.java", source)];
    let mut table = SymbolTable::new(Arc::new(crate::ClassPathIndex::empty()));
    enter_types(&units, &files, &mut table, &mut bag);
    CONST_EVALUATIONS.set(0);
    resolve_headers(&units, &files, &mut table, &mut bag);
    let field = table
        .get_source_class("T")
        .and_then(|c| c.find_field(Symbol::intern("c127")))
        .expect("last field");
    assert_eq!(field.const_value, Some(ConstValue::Int(128)));
    let count = CONST_EVALUATIONS.get();
    assert!(
        count > 0 && count <= 2 * 128,
        "{count} constant evaluations"
    );
}

#[derive(Clone, Copy)]
struct PendingConst<'a> {
    owner: Symbol,
    file_id: crate::span::FileId,
    field: Symbol,
    arena: &'a AstArena,
    init: ExprId,
}

fn resolve_constant_fields<'a, U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &'a [U],
    files: &[SourceFile],
    table: &mut SymbolTable,
    scopes: &AHashMap<crate::FileId, ConstantScopes>,
) {
    // These lookups precede finalize_phase2. Build the usual per-class
    // indexes now for classes with unevaluated constant candidates.
    for cls in &mut table.class_arena {
        if !cls.members_indexed
            && cls.fields.iter().any(|f| {
                f.is_final()
                    && f.has_initializer
                    && f.const_value.is_none()
                    && (f.ty.is_primitive() || f.ty.is_string())
            })
        {
            Arc::make_mut(cls).rebuild_member_indices();
        }
    }

    let collect_one = |unit_ref: &'a U| collect_unit_constants(unit_ref.borrow(), files, table);

    #[cfg(not(target_family = "wasm"))]
    let mut pending: Vec<PendingConst<'_>> = {
        use rayon::prelude::*;
        if units.len() >= 8 {
            crate::driver::run_parallel(|| units.par_iter().flat_map(collect_one).collect())
        } else {
            units.iter().flat_map(collect_one).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let mut pending: Vec<PendingConst<'_>> = units.iter().flat_map(collect_one).collect();

    // Retry a field only when every referenced pending constant has a value.
    // Cycles and nonconstant dependencies never become ready.
    let mut waiting: AHashMap<(Symbol, Symbol), Vec<usize>> = AHashMap::new();
    let mut blocked: Vec<(PendingConst<'_>, usize)> = Vec::new();
    let local_values = std::cell::RefCell::new(AHashMap::new());
    let empty = ConstantScopes::default();
    pending.reverse();
    while let Some(item) = pending.pop() {
        let dependencies = std::cell::RefCell::new(smallvec::SmallVec::new());
        #[cfg(test)]
        CONST_EVALUATIONS.set(CONST_EVALUATIONS.get() + 1);
        let lookup = ConstantLookup {
            arena: item.arena,
            file_id: item.file_id,
            table,
            scopes: scopes.get(&item.file_id).unwrap_or(&empty),
            local_values: &local_values,
            dependencies: &dependencies,
            visited_locals: std::cell::RefCell::default(),
        };
        let value = lookup.evaluate(item.init, item.owner, None);
        if let Some(value) = value {
            let Some(cls) = table.get_source_class_mut_sym(item.owner) else {
                continue;
            };
            let cls = Arc::make_mut(cls);
            let index = cls
                .field_index
                .get(&item.field)
                .map(|&i| i as usize)
                .or_else(|| cls.fields.iter().position(|f| f.name == item.field));
            if let Some(field) = index.and_then(|i| cls.fields.get_mut(i))
                && let Some(constant) = value.for_declaration(&field.ty)
            {
                field.const_value = Some(constant);
                if let Some(dependents) = waiting.remove(&(item.owner, item.field)) {
                    for id in dependents {
                        if let Some((deferred, remaining)) = blocked.get_mut(id) {
                            *remaining -= 1;
                            if *remaining == 0 {
                                pending.push(*deferred);
                            }
                        }
                    }
                }
            }
        } else if !dependencies.borrow().is_empty() {
            let dependencies = dependencies.into_inner();
            let id = blocked.len();
            blocked.push((item, dependencies.len()));
            for key in dependencies {
                waiting.entry(key).or_default().push(id);
            }
        }
    }
}

fn collect_unit_constants<'a>(
    unit: &'a CompilationUnit,
    files: &[SourceFile],
    table: &SymbolTable,
) -> Vec<PendingConst<'a>> {
    let mut out = Vec::new();
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                collect_pending_const_fields(
                    decl,
                    &unit.arena,
                    &pkg,
                    None,
                    unit.file_id,
                    table,
                    &mut out,
                );
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let file = find_file(files, unit.file_id);
            let cname = file.map_or_else(|| "Main".to_string(), compact_class_name);
            collect_pending_const_fields_in_members(
                &cname,
                members,
                &unit.arena,
                unit.file_id,
                table,
                &mut out,
            );
        }
        CompilationUnitKind::Modular(_) => {}
    }
    if !table.local_class_names.is_empty() {
        for stmt in &unit.arena.stmts {
            if let Stmt::LocalType(decl) = stmt {
                collect_pending_const_fields(
                    decl,
                    &unit.arena,
                    &pkg,
                    None,
                    unit.file_id,
                    table,
                    &mut out,
                );
            }
        }
    }
    if !table.anon_class_names.is_empty() {
        for expr in &unit.arena.exprs {
            if let ExprKind::NewClass(nc) = &expr.kind
                && let Some(body) = &nc.anonymous_body
                && let Some(owner) = table.anon_class_names.get(&(unit.file_id, expr.id))
            {
                collect_pending_const_fields_in_members(
                    owner,
                    body,
                    &unit.arena,
                    unit.file_id,
                    table,
                    &mut out,
                );
            }
        }
    }
    out
}

fn collect_pending_const_fields<'a>(
    decl: &'a TypeDecl,
    arena: &'a AstArena,
    pkg: &str,
    enclosing: Option<&str>,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    out: &mut Vec<PendingConst<'a>>,
) {
    let Some(name_id) = decl.name() else {
        return;
    };
    let internal_name = if let Some(local) = table.local_class_names.get(&(file_id, decl.span())) {
        local.to_string()
    } else if let Some(enc) = enclosing {
        format!("{enc}${}", name_id.name)
    } else if pkg.is_empty() {
        name_id.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_id.name)
    };
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return,
    };
    collect_pending_const_fields_in_members(&internal_name, members, arena, file_id, table, out);
    if let TypeDecl::Enum(decl) = decl {
        for constant in &decl.constants {
            if let Some(body) = &constant.body
                && let Some(owner) = table.local_class_names.get(&(file_id, constant.span))
            {
                collect_pending_const_fields_in_members(owner, body, arena, file_id, table, out);
            }
        }
    }
}

fn collect_pending_const_fields_in_members<'a>(
    owner: &str,
    members: &'a [MemberDecl],
    arena: &'a AstArena,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    out: &mut Vec<PendingConst<'a>>,
) {
    let Some(cls) = table.get_source_class(owner) else {
        return;
    };
    for m in members {
        if let MemberDecl::Type(nested) = m {
            collect_pending_const_fields(
                nested,
                arena,
                &cls.package,
                Some(owner),
                file_id,
                table,
                out,
            );
        }
        if let MemberDecl::Field(f) = m {
            for decl in &f.declarators {
                if let Some(init) = decl.init
                    && let Some(fsym) = cls.find_field(decl.name.name)
                    && fsym.is_final()
                    && (fsym.ty.is_primitive() || fsym.ty.is_string())
                    && fsym.const_value.is_none()
                {
                    out.push(PendingConst {
                        owner: cls.internal_name,
                        file_id,
                        field: decl.name.name,
                        arena,
                        init,
                    });
                }
            }
        }
    }
}

// A nonconstant local or ambiguous inherited field still hides an enclosing field or static import.
enum ConstantSource {
    Field(FieldSymbol),
    Local { index: usize, owner: Symbol },
    Ambiguous,
}

struct ConstantLookup<'a> {
    arena: &'a AstArena,
    file_id: crate::FileId,
    table: &'a SymbolTable,
    scopes: &'a ConstantScopes,
    local_values: &'a std::cell::RefCell<AHashMap<(crate::FileId, usize), ConstValue>>,
    dependencies: &'a std::cell::RefCell<smallvec::SmallVec<(Symbol, Symbol), 2>>,
    visited_locals: std::cell::RefCell<AHashSet<usize>>,
}

impl ConstantLookup<'_> {
    fn evaluate(&self, init: ExprId, owner: Symbol, head: Option<usize>) -> Option<ConstValue> {
        let lookup = |id| {
            #[cfg(test)]
            CONST_LOOKUPS.set(CONST_LOOKUPS.get() + 1);
            let source = match &self.arena.expr(id).kind {
                ExprKind::Ident(name) => self.value_source(&name.name, owner, head)?,
                ExprKind::FieldAccess { receiver, name } => {
                    let segments = extract_name_segments(self.arena, *receiver)?;
                    let first = segments.first()?;
                    // A qualified constant must have a type-name qualifier (JLS 15.29).
                    if self.value_source(first, owner, head).is_some() {
                        return None;
                    }
                    for (i, segment) in segments.iter().enumerate().skip(1) {
                        if let Some(prefix) = self.type_name(segments.get(..i)?, owner, head)
                            && !matches!(
                                self.table.lookup_field_inner(
                                    &ClassType::simple(prefix),
                                    Symbol::intern(segment),
                                    Some(owner.as_str()),
                                    false,
                                ),
                                Ok(None)
                            )
                        {
                            return None;
                        }
                    }
                    let target = self.type_name(&segments, owner, head)?;
                    let (field, _) = self.table.lookup_field_accessible(
                        &ClassType::simple(target),
                        &name.name,
                        &owner,
                    )?;
                    field.is_static().then_some(ConstantSource::Field(field))?
                }
                _ => return None,
            };
            match source {
                ConstantSource::Ambiguous => None,
                ConstantSource::Field(field) => {
                    if field.const_value.is_none() && field.is_final() && field.has_initializer {
                        self.dependencies
                            .borrow_mut()
                            .push((field.owner, field.name));
                    }
                    field.const_value
                }
                ConstantSource::Local { index, owner } => {
                    let local = self.scopes.bindings.get(index)?;
                    let ConstantBindingKind::Variable(Some((init, kind))) = local.kind else {
                        return None;
                    };
                    let key = (self.file_id, index);
                    if let Some(value) = self.local_values.borrow().get(&key) {
                        return Some(value.clone());
                    }
                    // Unresolved locals may occur repeatedly in one initializer.
                    // Their dependencies were recorded on the first visit.
                    if !self.visited_locals.borrow_mut().insert(index) {
                        return None;
                    }
                    // Resolve at the declaration, without later locals or the capturing
                    // class's fields. Cache successes only: a field may still be pending.
                    let mut value = self.evaluate(init, owner, local.previous)?;
                    if let Some(kind) = kind {
                        value = value.cast_to_primitive(kind)?;
                    }
                    self.local_values.borrow_mut().insert(key, value.clone());
                    Some(value)
                }
            }
        };
        crate::sema::const_eval::eval_const_expr_inner(self.arena, init, &lookup, true)
    }

    fn value_source(
        &self,
        name: &str,
        owner: Symbol,
        head: Option<usize>,
    ) -> Option<ConstantSource> {
        if let Some(index) = self.scopes.find(head, name, false) {
            return Some(ConstantSource::Local { index, owner });
        }
        let mut current = owner;
        loop {
            match self.table.lookup_field_inner(
                &ClassType::simple_sym(current),
                Symbol::intern(name),
                Some(owner.as_str()),
                false,
            ) {
                Ok(Some((field, _))) => return Some(ConstantSource::Field(field)),
                Err(()) => return Some(ConstantSource::Ambiguous),
                Ok(None) => {}
            }
            let Some(parent) = self.table.get_class_sym(current)?.enclosing_class else {
                break;
            };
            let captured = self.scopes.classes.get(&current).copied();
            if let Some(index) = self.scopes.find(captured, name, false) {
                return Some(ConstantSource::Local {
                    index,
                    owner: parent,
                });
            }
            current = parent;
        }
        imported_field(name, &owner, self.file_id, self.table).map(ConstantSource::Field)
    }

    fn type_name(&self, segments: &[&str], owner: Symbol, head: Option<usize>) -> Option<String> {
        if self.scopes.classes.is_empty() {
            return resolve_type_name(segments, &owner, self.file_id, self.table);
        }
        let (first, rest) = segments.split_first()?;
        let mut current = Some(owner);
        let mut scope = head;
        while scope.is_some() || current.is_some() {
            if let Some(index) = self.scopes.find(scope, first, true)
                && let ConstantBindingKind::LocalType(local) = self.scopes.bindings.get(index)?.kind
            {
                let visible = visible_local_type(self.table, &owner, local, first);
                return rest.iter().try_fold(visible.to_string(), |name, segment| {
                    find_nested_type_in_hierarchy(self.table, &name, segment)
                });
            }
            let Some(class) = current else {
                break;
            };
            scope = self.scopes.classes.get(&class).copied();
            current = self.table.get_class_sym(class)?.enclosing_class;
        }
        resolve_type_name(segments, &owner, self.file_id, self.table)
    }
}

/// A local type hides members of its declaring class, but a class nested inside
/// its scope can introduce a closer member type of the same name (JLS 6.4.1).
pub(super) fn visible_local_type(
    table: &SymbolTable,
    owner: &str,
    local: Symbol,
    name: &str,
) -> Symbol {
    let declaring = table.get_class_sym(local).and_then(|c| c.enclosing_class);
    let mut current = Symbol::lookup(owner);
    while let Some(class) = current {
        if Some(class) == declaring || class == local {
            break;
        }
        if let Some(member) = find_nested_type_in_hierarchy(table, &class, name) {
            return Symbol::intern(&member);
        }
        current = table.get_class_sym(class).and_then(|c| c.enclosing_class);
    }
    local
}

fn imported_field(
    name: &str,
    owner: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> Option<FieldSymbol> {
    let imports = table.import_scopes.get(&file_id)?;
    if let Some(pairs) = imports.single_statics.get(name) {
        for (import, member) in pairs {
            if let Some((field, _)) =
                table.lookup_field_accessible(&ClassType::simple(import.as_str()), member, owner)
                && field.is_static()
            {
                return Some(field);
            }
        }
    }
    imports.static_on_demand.iter().find_map(|import| {
        let (field, _) =
            table.lookup_field_accessible(&ClassType::simple(import.as_str()), name, owner)?;
        field.is_static().then_some(field)
    })
}

fn extract_name_segments(arena: &AstArena, expr_id: ExprId) -> Option<Vec<&str>> {
    match &arena.expr(expr_id).kind {
        ExprKind::Ident(id) => Some(vec![id.name.as_str()]),
        ExprKind::FieldAccess { receiver, name } => {
            let mut v = extract_name_segments(arena, *receiver)?;
            v.push(name.name.as_str());
            Some(v)
        }
        _ => None,
    }
}

fn detect_inheritance_cycles(table: &SymbolTable, diagnostics: &mut DiagnosticBag) {
    let check_one = |cls: &Arc<ClassSymbol>| -> Option<Diagnostic> {
        let name = cls.internal_name;
        let mut stack: smallvec::SmallVec<(Symbol, Vec<Symbol>), 8> = smallvec::SmallVec::new();
        if let Some(sc) = cls.super_class.as_ref() {
            let sc_sym = sc.internal_symbol();
            if sc_sym != Symbol::OBJECT {
                stack.push((sc_sym, vec![name, sc_sym]));
            }
        }
        for iface in &cls.interfaces {
            let i_sym = iface.internal_symbol();
            if i_sym != Symbol::OBJECT {
                stack.push((i_sym, vec![name, i_sym]));
            }
        }
        if stack.is_empty() {
            return None;
        }
        let mut visiting: AHashSet<Symbol> = AHashSet::new();
        visiting.insert(name);
        while let Some((cur, path)) = stack.pop() {
            if cur == name {
                let chain: String = path
                    .iter()
                    .map(|s| s.replace(['/', '$'], "."))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let mut diag = Diagnostic::error(
                    DiagnosticCode::CYCLE,
                    cls.name_span,
                    format!("cyclic inheritance involving {}", cls.simple_name),
                )
                .with_note(format!("inheritance cycle: {chain}"))
                .with_help(format!(
                    "break the inheritance cycle so `{}` does not directly or indirectly extend itself",
                    cls.simple_name
                ));
                for &mid in path.iter().skip(1).take(path.len().saturating_sub(2)) {
                    if let Some(mid_cls) = table.get_source_class_sym(mid)
                        && !mid_cls.name_span.file.is_synthetic()
                        && mid_cls.name_span != cls.name_span
                    {
                        diag = diag.with_label(Label::secondary(
                            mid_cls.name_span,
                            format!("`{}` participates in the cycle here", mid_cls.simple_name),
                        ));
                    }
                }
                return Some(diag);
            }
            if !visiting.insert(cur) {
                continue;
            }
            if let Some(parent) = table.get_class_sym(cur) {
                if let Some(sc) = parent.super_class.as_ref() {
                    let sc_sym = sc.internal_symbol();
                    if sc_sym != Symbol::OBJECT {
                        let mut next_path = path.clone();
                        next_path.push(sc_sym);
                        stack.push((sc_sym, next_path));
                    }
                }
                for iface in &parent.interfaces {
                    let i_sym = iface.internal_symbol();
                    if i_sym != Symbol::OBJECT {
                        let mut next_path = path.clone();
                        next_path.push(i_sym);
                        stack.push((i_sym, next_path));
                    }
                }
                // JLS §8.1.4 / §9.1.3: a type also depends on the enclosing types of any supertype
                // (catches `class Outer extends Outer.Inner {}`), but not on its own enclosing type.
                if path.len() > 1
                    && let Some(enc) = parent.enclosing_class
                    && enc != Symbol::OBJECT
                {
                    let mut next_path = path;
                    next_path.push(enc);
                    stack.push((enc, next_path));
                }
            }
        }
        None
    };

    #[cfg(not(target_family = "wasm"))]
    let cycle_diags: Vec<Diagnostic> = {
        use rayon::prelude::*;
        if table.class_arena.len() >= 64 {
            crate::driver::run_parallel(|| {
                table.class_arena.par_iter().filter_map(check_one).collect()
            })
        } else {
            table.class_arena.iter().filter_map(check_one).collect()
        }
    };
    #[cfg(target_family = "wasm")]
    let cycle_diags: Vec<Diagnostic> = table.class_arena.iter().filter_map(check_one).collect();

    diagnostics.extend(cycle_diags);
}

fn primitive_type_arg_diag(span: crate::span::Span, ty: &Type) -> Diagnostic {
    let disp = ty.to_string();
    let mut diag = Diagnostic::error(DiagnosticCode::PRIMITIVE_TYPE_ARG, span, "unexpected type")
        .with_ide_message(format!(
            "primitive type `{disp}` cannot be used as a generic type argument"
        ))
        .with_detail("required: reference")
        .with_detail(format!("found:    {disp}"))
        .with_help(primitive_type_arg_help(ty));
    if let Some(wrapper) = boxed_wrapper_suggestion(&disp) {
        diag = diag.with_suggestion(Suggestion::new(
            span,
            wrapper,
            format!("use `{wrapper}` instead of `{disp}`"),
            Applicability::MachineApplicable,
        ));
    }
    diag
}

fn primitive_type_arg_help(ty: &Type) -> String {
    let disp = ty.to_string();
    if let Some(wrapper) = boxed_wrapper_suggestion(&disp) {
        format!("use the boxed wrapper type `{wrapper}` instead of primitive `{disp}`")
    } else {
        "generic type arguments must be reference types".to_string()
    }
}

pub(crate) fn make_import_suggestion(
    file_id: crate::span::FileId,
    table: &SymbolTable,
    fqn: &str,
    applicability: Applicability,
) -> Option<Suggestion> {
    if file_id.is_synthetic() {
        return None;
    }
    let (offset, needs_leading_nl) = table
        .import_scopes
        .get(&file_id)
        .map_or((0, false), |s| s.import_insert_pos);
    let replacement = if needs_leading_nl {
        format!("\nimport {fqn};")
    } else {
        format!("import {fqn};\n")
    };
    Some(Suggestion::new(
        crate::span::Span::new(file_id, TextRange::new(offset, offset)),
        replacement,
        format!("Import '{fqn}'"),
        applicability,
    ))
}

pub(crate) fn suggest_unresolved_type_help(
    names: &[&str],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> String {
    suggest_unresolved_type_infos(
        names,
        crate::span::Span::SYNTHETIC,
        enclosing_class,
        file_id,
        table,
    )
    .0
}

pub(crate) fn suggest_unresolved_type_info(
    names: &[&str],
    span: crate::span::Span,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> (String, Option<Suggestion>) {
    let (help, mut suggs) =
        suggest_unresolved_type_infos(names, span, enclosing_class, file_id, table);
    (help, suggs.drain(..).next())
}

/// Collect unified auto-import candidates (common JDK types, workspace classes, and full classpath
/// index) or Damerau-Levenshtein typo fixes for an unresolved type name.
#[expect(
    clippy::too_many_lines,
    reason = "Aggregates common JDK imports, workspace classes, classpath index candidates, and typo suggestions"
)]
pub(crate) fn suggest_unresolved_type_infos(
    names: &[&str],
    span: crate::span::Span,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> (String, Vec<Suggestion>) {
    if let [simple] = names {
        let mut import_fqns: Vec<String> = Vec::new();
        let existing_imports = table.import_scopes.get(&file_id);
        let cur_pkg = existing_imports.map_or("", |s| s.package.as_str());
        let already_imported = |fqn: &str| {
            let internal = fqn.replace('.', "/");
            existing_imports.is_some_and(|sc| sc.single_types.values().any(|v| v == &internal))
        };

        let has_common_jdk = if let Some(fqn) = suggest_common_jdk_import(simple)
            && !already_imported(fqn)
        {
            import_fqns.push(fqn.to_string());
            true
        } else {
            false
        };

        // Search workspace source classes in other packages for an exact simple-name match.
        let mut ws_matches: Vec<String> = Vec::new();
        for cls in table.source_classes_iter() {
            if cls.enclosing_class.is_none()
                && cls.simple_name == *simple
                && !cls.package.is_empty()
                && cls.package.as_str() != cur_pkg
                && table.visible_type(file_id, cls.internal_name.as_str(), enclosing_class)
            {
                let fqn = cls.internal_name.replace('/', ".");
                if !already_imported(&fqn) && !import_fqns.contains(&fqn) {
                    ws_matches.push(fqn);
                }
            }
        }
        ws_matches.sort();
        ws_matches.dedup();
        import_fqns.extend(ws_matches);

        // Search the full JDK + user classpath index for any other exact public class match
        // (e.g. `HttpClient`, `ReentrantLock`, third-party JAR classes) when the identifier looks
        // like a type name.
        if import_fqns.len() < 5 && simple.chars().next().is_some_and(char::is_uppercase) {
            let mut cp_matches: Vec<String> = table
                .classpath
                .search_classes_by_simple_name(simple, true, 8)
                .into_iter()
                .filter(|internal| {
                    internal.contains('/')
                        && !internal.starts_with("java/lang/")
                        && !internal.contains('$')
                        && table.visible_type(file_id, internal, enclosing_class)
                })
                .map(|internal| internal.replace('/', "."))
                .filter(|fqn| !already_imported(fqn) && !import_fqns.contains(fqn))
                .collect();
            cp_matches.sort_by(|a, b| {
                let rank = |s: &str| -> u8 {
                    if s.starts_with("java.util.") {
                        0
                    } else if s.starts_with("java.") {
                        1
                    } else if s.starts_with("javax.") {
                        2
                    } else {
                        3
                    }
                };
                rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
            });
            cp_matches.dedup();
            for fqn in cp_matches {
                if import_fqns.len() >= 5 {
                    break;
                }
                import_fqns.push(fqn);
            }
        }

        if let Some(first_fqn) = import_fqns.first() {
            let help = format!("consider importing `{first_fqn}`: `import {first_fqn};`");
            let single_candidate = import_fqns.len() == 1;
            let suggs: Vec<Suggestion> = import_fqns
                .iter()
                .enumerate()
                .filter_map(|(idx, fqn)| {
                    let applicability = if idx == 0 && (single_candidate || has_common_jdk) {
                        Applicability::MachineApplicable
                    } else {
                        Applicability::MaybeIncorrect
                    };
                    make_import_suggestion(file_id, table, fqn, applicability)
                })
                .collect();
            return (help, suggs);
        }
        let mut candidates: Vec<&str> = Vec::new();
        if let Some(sc) = table.import_scopes.get(&file_id) {
            for k in sc.single_types.keys() {
                candidates.push(k.as_str());
            }
            if let Some(pkg_sym) = Symbol::lookup(&sc.package)
                && let Some(classes) = table.source_packages.get(&pkg_sym)
            {
                for &cls_sym in classes {
                    if let Some(c) = table.get_source_class_sym(cls_sym)
                        && !c.simple_name.is_empty()
                    {
                        candidates.push(c.simple_name.as_str());
                    }
                }
            }
        }
        if !enclosing_class.is_empty()
            && let Some(cls) = table.get_class(enclosing_class)
        {
            for &nested_name in cls.nested_classes.keys() {
                candidates.push(nested_name.as_str());
            }
        }
        // Common `java.lang` types for typos like `Strng`, `string`, `Objct`, `Intger`.
        candidates.extend([
            "Boolean",
            "Byte",
            "CharSequence",
            "Character",
            "Class",
            "Comparable",
            "Double",
            "Enum",
            "Error",
            "Exception",
            "Float",
            "Integer",
            "Iterable",
            "Long",
            "Math",
            "Number",
            "Object",
            "Record",
            "Runnable",
            "RuntimeException",
            "Short",
            "String",
            "StringBuffer",
            "StringBuilder",
            "System",
            "Thread",
            "Throwable",
            "Void",
        ]);
        if let Some(best) = suggest_similar_name(simple, candidates) {
            let suggs = (!span.file.is_synthetic())
                .then(|| {
                    Suggestion::new(
                        span,
                        best,
                        format!("rename to `{best}`"),
                        Applicability::MaybeIncorrect,
                    )
                })
                .into_iter()
                .collect();
            return (format!("did you mean `{best}`?"), suggs);
        }
    }
    (
        "check the type name spelling, add an `import`, or verify the dependency is on `--class-path`"
            .to_string(),
        Vec::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::Span;

    #[test]
    fn enter_helpers_suggestions_and_qualified_refs() {
        let table = SymbolTable::new(Arc::new(crate::classpath::ClassPathIndex::empty()));
        let help = suggest_unresolved_type_help(&["Strng"], "", crate::span::FileId(0), &table);
        assert!(help.contains("String"), "{help}");
        let (help2, sugg) = suggest_unresolved_type_info(
            &["Strng"],
            Span::new(crate::span::FileId(0), TextRange::new(0, 5)),
            "",
            crate::span::FileId(0),
            &table,
        );
        assert!(help2.contains("String") && sugg.is_some());

        let mut sink = TypeUseSink::Ignore;
        sink.record(&table, Span::SYNTHETIC, Span::SYNTHETIC);

        let sp = Span::SYNTHETIC;
        let prim = TypeRef::Primitive {
            kind: crate::ast::PrimitiveKind::Int,
            annotations: Vec::new(),
            span: sp,
        };
        assert!(!type_ref_has_qualified_name(&prim));
        assert!(!type_ref_has_qualified_name(&TypeRef::Array {
            element: Box::new(prim.clone()),
            annotations: Vec::new(),
            span: sp,
        }));
        assert!(!type_ref_has_qualified_name(&TypeRef::Wildcard {
            annotations: Vec::new(),
            bound: None,
            span: sp,
        }));
        assert!(!type_ref_has_qualified_name(&TypeRef::Wildcard {
            annotations: Vec::new(),
            bound: Some(WildcardBound::Extends(Box::new(prim.clone()))),
            span: sp,
        }));
        assert!(!type_ref_has_qualified_name(&TypeRef::Intersection(
            vec![prim.clone()],
            sp
        )));
        assert!(!type_ref_has_qualified_name(&TypeRef::Union(
            vec![prim],
            sp
        )));
        assert_eq!(
            primitive_type_arg_help(&Type::Void),
            "generic type arguments must be reference types"
        );
    }
}
