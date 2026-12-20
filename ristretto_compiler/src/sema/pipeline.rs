use super::env::{SymbolTable, UnitSema};
use super::{check, enter, flow, hierarchy_check, inspections};
use crate::ast::CompilationUnit;
use crate::classpath::ClassPathIndex;
use crate::diagnostic::DiagnosticBag;
use crate::options::LintOptions;
use crate::span::SourceFile;
use crate::version::SourceVersion;
use std::sync::Arc;

type BridgeEntry = (crate::Symbol, Vec<super::env::BridgeMethod>);
type ScopedHierarchyResult = (usize, Option<BridgeEntry>, DiagnosticBag);

/// Complete semantic analysis output for a set of compilation units.
#[derive(Debug)]
pub struct SemanticResult {
    /// Global symbol table containing source + lazily cached binary classes.
    pub symbols: SymbolTable,
    /// Per-unit semantic side-tables in the same order as the input `units`.
    pub units: Vec<UnitSema>,
}

impl SemanticResult {
    pub(crate) fn signature_candidates(&self) -> Vec<(crate::FileId, crate::Symbol)> {
        let mut candidates = Vec::new();
        let mut names = ahash::AHashSet::new();
        for unit in &self.units {
            let symbols = self.symbols.for_file(unit.file_id);
            unit.binary_signature_types(symbols, &mut names);
            for name in names.drain() {
                // User binaries can lose to a newer source or -Xprefer:source.
                if !symbols.contains_source_class_sym(name)
                    && (symbols.classpath.has_user_class(name)
                        || !symbols.class_exists(name.as_str()))
                {
                    candidates.push((unit.file_id, name));
                }
            }
        }
        candidates.sort_unstable_by_key(|(id, name)| (*id, name.as_str()));
        candidates
    }
}

/// Run all 5 semantic analysis phases across `units`, parallelizing body checking and flow analysis
/// across CPU cores on native targets via `rayon`.
#[must_use]
pub fn analyze(
    units: &[CompilationUnit],
    files: &[SourceFile],
    classpath: Arc<ClassPathIndex>,
    version: SourceVersion,
    diagnostics: &mut DiagnosticBag,
) -> SemanticResult {
    analyze_with_options(
        units,
        files,
        classpath,
        version,
        &LintOptions::default(),
        false,
        diagnostics,
    )
}

/// Run all 5 semantic analysis phases across `units` with explicit lint and deprecation warning settings.
#[must_use]
pub fn analyze_with_options(
    units: &[CompilationUnit],
    files: &[SourceFile],
    classpath: Arc<ClassPathIndex>,
    version: SourceVersion,
    lint: &LintOptions,
    deprecation: bool,
    diagnostics: &mut DiagnosticBag,
) -> SemanticResult {
    let mut symbols = SymbolTable::new(classpath);
    enter::enter_modules(units, files, &mut symbols, diagnostics);
    analyze_inner(
        units,
        files,
        symbols,
        version,
        lint,
        deprecation,
        diagnostics,
    )
}

fn populate_module_packages<U: std::borrow::Borrow<CompilationUnit>>(
    units: &[U],
    files: &[SourceFile],
    options: &crate::CompilerOptions,
    vfs: &dyn crate::vfs::VirtualFileSystem,
    symbols: &mut SymbolTable,
) {
    let matcher = crate::driver::ModuleRootMatcher::new(&options.module_source_path);
    if options.module_source_path.is_empty() {
        if symbols.source_modules.len() == 1
            && let Some(dir) = &options.output_dir
            && let Some(module) = symbols.source_modules.keys().next()
            && let Some(view) = symbols.classpath.with_module_output(dir, module)
        {
            symbols.classpath = view;
        }
    } else {
        let owners = Arc::make_mut(&mut symbols.file_modules);
        for file in files {
            if let Some(name) = matcher.module_of(&file.path) {
                owners.insert(file.id, name);
            }
        }
    }
    if !symbols.source_modules.is_empty() {
        let source_modules = Arc::make_mut(&mut symbols.source_modules);
        // Pre-populate each module's known packages from parsed units so `source_modules` can be
        // shared read-only via `Arc` across parallel module waves and we skip redundant `read_dir` calls.
        for unit_ref in units {
            let unit = unit_ref.borrow();
            let has_types = match &unit.kind {
                crate::ast::CompilationUnitKind::Ordinary(decls) => !decls.is_empty(),
                crate::ast::CompilationUnitKind::CompactSourceFile(_) => true,
                crate::ast::CompilationUnitKind::Modular(_) => false,
            };
            if !has_types {
                continue;
            }
            if let Some(mod_name) = symbols.file_modules.get(&unit.file_id)
                && let Some(module) = source_modules.get_mut(mod_name)
            {
                let pkg = unit
                    .package
                    .as_ref()
                    .map_or_else(String::new, |p| p.name.to_internal());
                module.packages.insert(pkg);
            }
        }
        let mut archives = ahash::AHashMap::new();
        for unit in units {
            let crate::ast::CompilationUnitKind::Modular(decl) = &unit.borrow().kind else {
                continue;
            };
            let Some(module) = source_modules.get_mut(&decl.name.to_dotted()) else {
                continue;
            };
            if let Some(output) = &options.output_dir {
                let root = if options.module_source_path.is_empty() {
                    output.clone()
                } else {
                    output.join(&module.name)
                };
                symbols.classpath.collect_output_packages(
                    &root,
                    &module.name,
                    &mut module.packages,
                );
            }
            for directive in &decl.directives {
                let (crate::ast::ModuleDirective::Exports { package, .. }
                | crate::ast::ModuleDirective::Opens { package, .. }) = directive
                else {
                    continue;
                };
                let package = package.to_internal();
                if module.packages.contains(&package) {
                    continue;
                }
                let mut roots = matcher
                    .roots_for(&module.name)
                    .chain(options.source_path.iter().cloned());
                if roots.any(|root| {
                    if vfs.is_file(&root) {
                        return archives
                            .entry(root)
                            .or_insert_with_key(|path| {
                                crate::sourcepath::archive_packages(path, options, vfs)
                            })
                            .contains(&package);
                    }
                    vfs.read_dir_typed(&root.join(&package))
                        .is_ok_and(|entries| {
                            entries.iter().any(|(path, is_file, _)| {
                                *is_file && path.extension().is_some_and(|ext| ext == "java")
                            })
                        })
                }) {
                    module.packages.insert(package);
                }
            }
        }
    }
}

/// Run Phases 1-3 (module entry, type entry, header resolution, import validation, and hierarchy
/// checks) without running body checking or flow analysis. Used by [`crate::Workspace`] to cache
/// the global [`SymbolTable`] across body-only edits and selectively re-check dirty units.
#[expect(
    clippy::too_many_lines,
    reason = "Mirrors analyze_configured Phases 1-3 for both single-module and multi-module workspaces"
)]
pub(crate) fn analyze_headers_configured<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    classpath: Arc<ClassPathIndex>,
    options: &crate::CompilerOptions,
    vfs: &dyn crate::vfs::VirtualFileSystem,
    track_type_uses: bool,
    diagnostics: &mut DiagnosticBag,
) -> SymbolTable {
    let mut symbols = SymbolTable::new(classpath);
    if track_type_uses {
        symbols.enable_type_use_tracking();
    }
    for package in crate::sourcepath::wildcard_packages(units, options, &symbols.classpath, vfs) {
        symbols.source_packages.entry(package).or_default();
    }
    enter::enter_modules(units, files, &mut symbols, diagnostics);
    populate_module_packages(units, files, options, vfs, &mut symbols);

    let version = options.source_version;
    if symbols.source_modules.len() <= 1 {
        enter::enter_scoped_types(units, files, &mut symbols, version, diagnostics);
        enter::resolve_headers(units, files, &mut symbols, diagnostics);
        symbols.finalize_phase2();
        enter::validate_imports(units, &mut symbols, diagnostics);
        hierarchy_check::check_hierarchies(&mut symbols, diagnostics);
        return symbols;
    }

    let mut pending = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (index, unit_ref) in units.iter().enumerate() {
        let name = symbols
            .file_modules
            .get(&unit_ref.borrow().file_id)
            .cloned()
            .unwrap_or_default();
        pending.entry(name).or_default().push(index);
    }

    let mut module_order: Vec<String> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let mut ready: Vec<String> = pending
            .keys()
            .filter(|name| {
                symbols.source_modules.get(*name).is_none_or(|module| {
                    module.requires.iter().all(|dep| !pending.contains_key(dep))
                })
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            let Some(first) = pending.keys().next().cloned() else {
                break;
            };
            ready.push(first);
        }
        let wave_inputs: Vec<(String, Vec<usize>, SymbolTable)> = ready
            .into_iter()
            .map(|name| {
                let indices = pending.remove(&name).unwrap_or_default();
                let scope = symbols.module_scope(&name);
                (name, indices, scope)
            })
            .collect();

        let run_module_headers = |(name, indices, mut scope): (String, Vec<usize>, SymbolTable)| {
            let batch: Vec<&CompilationUnit> = indices
                .iter()
                .filter_map(|&i| units.get(i).map(std::borrow::Borrow::borrow))
                .collect();
            let mut mod_diags = DiagnosticBag::new();
            enter::enter_scoped_types(&batch, files, &mut scope, version, &mut mod_diags);
            enter::resolve_headers(&batch, files, &mut scope, &mut mod_diags);
            scope.finalize_phase2();
            enter::validate_imports(&batch, &mut scope, &mut mod_diags);
            scope.exported_view = Some(scope.build_exported_view(&name));
            (name, scope, mod_diags)
        };

        #[cfg(not(target_family = "wasm"))]
        let wave_outputs: Vec<(String, SymbolTable, DiagnosticBag)> = if wave_inputs.len() > 1 {
            use rayon::prelude::*;
            crate::driver::run_parallel(|| {
                wave_inputs
                    .into_par_iter()
                    .map(run_module_headers)
                    .collect()
            })
        } else {
            wave_inputs.into_iter().map(run_module_headers).collect()
        };

        #[cfg(target_family = "wasm")]
        let wave_outputs: Vec<(String, SymbolTable, DiagnosticBag)> =
            wave_inputs.into_iter().map(run_module_headers).collect();

        for (name, scope, mod_diags) in wave_outputs {
            diagnostics.extend(mod_diags.into_vec());
            if symbols.track_type_uses {
                symbols
                    .class_arena
                    .extend(scope.class_arena.iter().cloned());
                if let Some(uses) = scope.type_uses.as_ref() {
                    for entry in uses {
                        symbols.record_type_use(*entry.key(), *entry.value());
                    }
                }
            }
            module_order.push(name.clone());
            symbols.module_scopes.insert(name, scope);
        }
    }

    let mut class_jobs: Vec<(usize, usize)> = Vec::new();
    let scope_refs: Vec<(&str, &SymbolTable)> = module_order
        .iter()
        .filter_map(|name| {
            symbols
                .module_scopes
                .get(name.as_str())
                .map(|s| (name.as_str(), s))
        })
        .collect();
    for (scope_idx, (_, scope)) in scope_refs.iter().enumerate() {
        for cls_idx in 0..scope.class_arena.len() {
            class_jobs.push((scope_idx, cls_idx));
        }
    }
    let run_one_hierarchy = |(scope_idx, cls_idx): &(usize, usize)| {
        let Some(&(_, scope)) = scope_refs.get(*scope_idx) else {
            return (*scope_idx, None, DiagnosticBag::new());
        };
        let Some(cls) = scope.class_arena.get(*cls_idx) else {
            return (*scope_idx, None, DiagnosticBag::new());
        };
        let (bridge, bag) = hierarchy_check::check_class_hierarchy(cls, scope);
        (*scope_idx, bridge, bag)
    };
    #[cfg(not(target_family = "wasm"))]
    let hier_results: Vec<ScopedHierarchyResult> = if class_jobs.len() >= 16 {
        use rayon::prelude::*;
        crate::driver::run_parallel(|| class_jobs.par_iter().map(run_one_hierarchy).collect())
    } else {
        class_jobs.iter().map(run_one_hierarchy).collect()
    };
    #[cfg(target_family = "wasm")]
    let hier_results: Vec<ScopedHierarchyResult> =
        class_jobs.iter().map(run_one_hierarchy).collect();

    let scope_names: Vec<String> = scope_refs
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let mut per_scope_bridges: Vec<Vec<BridgeEntry>> = vec![Vec::new(); scope_names.len()];
    for (scope_idx, bridge_opt, bag) in hier_results {
        if let Some(entry) = bridge_opt
            && let Some(bucket) = per_scope_bridges.get_mut(scope_idx)
        {
            bucket.push(entry);
        }
        diagnostics.extend(bag.into_vec());
    }
    for (mod_name, bridges) in scope_names.into_iter().zip(per_scope_bridges) {
        if !bridges.is_empty()
            && let Some(scope) = symbols.module_scopes.get_mut(&mod_name)
        {
            scope.bridge_methods = bridges.into_iter().collect();
        }
    }
    symbols
}

/// Run Phases 4 & 5 (body type-checking + control-flow analysis) on a single compilation unit.
#[must_use]
pub(crate) fn check_single_unit(
    unit: &CompilationUnit,
    file: &SourceFile,
    symbols: &SymbolTable,
    options: &crate::CompilerOptions,
) -> (UnitSema, DiagnosticBag) {
    let scope = symbols.for_file(unit.file_id);
    let (sema, mut bag) = check::check_unit_with_lint(
        unit,
        file,
        scope,
        options.source_version,
        &options.lint,
        options.deprecation,
    );
    flow::check_flow_with_lint(unit, file, &sema, scope, &options.lint, &mut bag);
    inspections::check_inspections(unit, file, &sema, scope, &options.lint, &mut bag);
    (sema, bag)
}

/// Apply qualified anonymous-class supertype overrides discovered in Phase 4 onto `symbols`.
pub(crate) fn apply_anon_super_overrides(symbols: &mut SymbolTable, sema: &UnitSema) {
    if sema.anon_super_overrides.is_empty() && sema.inferred_diamonds.is_empty() {
        return;
    }
    let apply_overrides = |target_scope: &mut SymbolTable| {
        for (&name, (inferred, bridges)) in &sema.inferred_diamonds {
            if let Some(cls) = target_scope.get_source_class_mut_sym(name) {
                Arc::make_mut(cls).set_diamond_super(inferred.clone());
                if !bridges.is_empty() {
                    target_scope.bridge_methods.insert(name, bridges.clone());
                }
                target_scope.refresh_source_ancestors(name);
            }
        }
        for (anon_name, (sc, ifs)) in &sema.anon_super_overrides {
            // Preserve the parameterized superclass installed above.
            if sema
                .inferred_diamonds
                .contains_key(&crate::Symbol::intern(anon_name))
            {
                continue;
            }
            if let Some(arc_cls) = target_scope.get_source_class_mut(anon_name) {
                let cls = Arc::make_mut(arc_cls);
                let anon_sym = cls.internal_name;
                cls.super_class = Some(crate::types::Type::class(sc.as_str()));
                cls.interfaces = ifs.iter().map(crate::types::Type::class).collect();
                target_scope.refresh_source_ancestors(anon_sym);
            }
        }
    };
    let mod_name = symbols.file_modules.get(&sema.file_id).cloned();
    if let Some(scope) = mod_name
        .as_deref()
        .and_then(|n| symbols.module_scopes.get_mut(n))
    {
        apply_overrides(scope);
    } else {
        apply_overrides(symbols);
    }
}

/// Analyze compiler or workspace inputs, including source packages outside the input set.
pub(crate) fn analyze_configured(
    units: &[CompilationUnit],
    files: &[SourceFile],
    classpath: Arc<ClassPathIndex>,
    options: &crate::CompilerOptions,
    vfs: &dyn crate::vfs::VirtualFileSystem,
    track_type_uses: bool,
    diagnostics: &mut DiagnosticBag,
) -> SemanticResult {
    let mut symbols = SymbolTable::new(classpath);
    if track_type_uses {
        symbols.enable_type_use_tracking();
    }
    // A wildcard import may denote a package whose sources are all shadowed.
    // Establish its existence without parsing unrelated compilation units.
    for package in crate::sourcepath::wildcard_packages(units, options, &symbols.classpath, vfs) {
        symbols.source_packages.entry(package).or_default();
    }
    enter::enter_modules(units, files, &mut symbols, diagnostics);
    populate_module_packages(units, files, options, vfs, &mut symbols);
    analyze_inner(
        units,
        files,
        symbols,
        options.source_version,
        &options.lint,
        options.deprecation,
        diagnostics,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Multi-module pipeline separates DAG-ordered Phases 1-2 from flat global parallel Phases 3-5"
)]
fn analyze_inner(
    units: &[CompilationUnit],
    files: &[SourceFile],
    mut symbols: SymbolTable,
    version: SourceVersion,
    lint: &LintOptions,
    deprecation: bool,
    diagnostics: &mut DiagnosticBag,
) -> SemanticResult {
    if symbols.source_modules.len() <= 1 {
        return analyze_scope(
            units,
            files,
            symbols,
            version,
            lint,
            deprecation,
            diagnostics,
        );
    }
    let mut pending = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (index, unit) in units.iter().enumerate() {
        let name = symbols
            .file_modules
            .get(&unit.file_id)
            .cloned()
            .unwrap_or_default();
        pending.entry(name).or_default().push(index);
    }

    // Stage 1: Module-DAG topological waves for Phases 1 & 2 ONLY (type entry, header resolution,
    // member/ancestor index precomputation, import validation, and exported-view construction).
    // Running Phases 3-5 afterwards in a flat global parallel pass eliminates wave-barrier stalls.
    let mut module_order: Vec<String> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let mut ready: Vec<String> = pending
            .keys()
            .filter(|name| {
                symbols.source_modules.get(*name).is_none_or(|module| {
                    module.requires.iter().all(|dep| !pending.contains_key(dep))
                })
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            let Some(first) = pending.keys().next().cloned() else {
                break;
            };
            ready.push(first);
        }
        let wave_inputs: Vec<(String, Vec<usize>, SymbolTable)> = ready
            .into_iter()
            .map(|name| {
                let indices = pending.remove(&name).unwrap_or_default();
                let scope = symbols.module_scope(&name);
                (name, indices, scope)
            })
            .collect();

        let run_module_headers = |(name, indices, mut scope): (String, Vec<usize>, SymbolTable)| {
            let batch: Vec<&CompilationUnit> =
                indices.iter().filter_map(|&i| units.get(i)).collect();
            let mut mod_diags = DiagnosticBag::new();
            enter::enter_scoped_types(&batch, files, &mut scope, version, &mut mod_diags);
            enter::resolve_headers(&batch, files, &mut scope, &mut mod_diags);
            scope.finalize_phase2();
            enter::validate_imports(&batch, &mut scope, &mut mod_diags);
            scope.exported_view = Some(scope.build_exported_view(&name));
            (name, scope, mod_diags)
        };

        #[cfg(not(target_family = "wasm"))]
        let wave_outputs: Vec<(String, SymbolTable, DiagnosticBag)> = if wave_inputs.len() > 1 {
            use rayon::prelude::*;
            crate::driver::run_parallel(|| {
                wave_inputs
                    .into_par_iter()
                    .map(run_module_headers)
                    .collect()
            })
        } else {
            wave_inputs.into_iter().map(run_module_headers).collect()
        };

        #[cfg(target_family = "wasm")]
        let wave_outputs: Vec<(String, SymbolTable, DiagnosticBag)> =
            wave_inputs.into_iter().map(run_module_headers).collect();

        for (name, scope, mod_diags) in wave_outputs {
            diagnostics.extend(mod_diags.into_vec());
            if symbols.track_type_uses {
                symbols
                    .class_arena
                    .extend(scope.class_arena.iter().cloned());
                if let Some(uses) = scope.type_uses.as_ref() {
                    for entry in uses {
                        symbols.record_type_use(*entry.key(), *entry.value());
                    }
                }
            }
            module_order.push(name.clone());
            symbols.module_scopes.insert(name, scope);
        }
    }
    // Stage 2a: Flat global parallel Phase 3 (hierarchy, override, sealed, and bridge checks)
    // across every source class in every module simultaneously with zero wave stalls.
    let mut class_jobs: Vec<(usize, usize)> = Vec::new();
    let scope_refs: Vec<(&str, &SymbolTable)> = module_order
        .iter()
        .filter_map(|name| {
            symbols
                .module_scopes
                .get(name.as_str())
                .map(|s| (name.as_str(), s))
        })
        .collect();
    for (scope_idx, (_, scope)) in scope_refs.iter().enumerate() {
        for cls_idx in 0..scope.class_arena.len() {
            class_jobs.push((scope_idx, cls_idx));
        }
    }

    let run_one_hierarchy = |(scope_idx, cls_idx): &(usize, usize)| {
        let Some(&(_, scope)) = scope_refs.get(*scope_idx) else {
            return (*scope_idx, None, DiagnosticBag::new());
        };
        let Some(cls) = scope.class_arena.get(*cls_idx) else {
            return (*scope_idx, None, DiagnosticBag::new());
        };
        let (bridge, bag) = hierarchy_check::check_class_hierarchy(cls, scope);
        (*scope_idx, bridge, bag)
    };

    #[cfg(not(target_family = "wasm"))]
    let hier_results: Vec<ScopedHierarchyResult> = if class_jobs.len() >= 16 {
        use rayon::prelude::*;
        crate::driver::run_parallel(|| class_jobs.par_iter().map(run_one_hierarchy).collect())
    } else {
        class_jobs.iter().map(run_one_hierarchy).collect()
    };

    #[cfg(target_family = "wasm")]
    let hier_results: Vec<ScopedHierarchyResult> =
        class_jobs.iter().map(run_one_hierarchy).collect();

    let scope_names: Vec<String> = scope_refs
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let mut per_scope_bridges: Vec<Vec<BridgeEntry>> = vec![Vec::new(); scope_names.len()];
    for (scope_idx, bridge_opt, bag) in hier_results {
        if let Some(entry) = bridge_opt
            && let Some(bucket) = per_scope_bridges.get_mut(scope_idx)
        {
            bucket.push(entry);
        }
        diagnostics.extend(bag.into_vec());
    }
    for (mod_name, bridges) in scope_names.into_iter().zip(per_scope_bridges) {
        if !bridges.is_empty()
            && let Some(scope) = symbols.module_scopes.get_mut(&mod_name)
        {
            scope.bridge_methods = bridges.into_iter().collect();
        }
    }
    // Stage 2b: Flat global parallel Phases 4 & 5 (body type-checking + flow analysis)
    // across all compilation units across all modules simultaneously!
    let check_one_unit = |unit: &CompilationUnit| {
        let scope = symbols.for_file(unit.file_id);
        let file = find_file(files, unit.file_id);
        let (sema, mut bag) =
            check::check_unit_with_lint(unit, file, scope, version, lint, deprecation);
        flow::check_flow_with_lint(unit, file, &sema, scope, lint, &mut bag);
        inspections::check_inspections(unit, file, &sema, scope, lint, &mut bag);
        (sema, bag)
    };

    #[cfg(not(target_family = "wasm"))]
    let per_unit: Vec<(UnitSema, DiagnosticBag)> = if units.len() >= 4 {
        use rayon::prelude::*;
        crate::driver::run_parallel(|| units.par_iter().map(check_one_unit).collect())
    } else {
        units.iter().map(check_one_unit).collect()
    };

    #[cfg(target_family = "wasm")]
    let per_unit: Vec<(UnitSema, DiagnosticBag)> = units.iter().map(check_one_unit).collect();

    let mut unit_semas = Vec::with_capacity(per_unit.len());
    for (sema, bag) in per_unit {
        apply_anon_super_overrides(&mut symbols, &sema);
        unit_semas.push(sema);
        diagnostics.extend(bag.into_vec());
    }
    if symbols.track_type_uses {
        let mut collected = Vec::new();
        for scope in symbols.module_scopes.values() {
            if let Some(uses) = scope.type_uses.as_ref() {
                for entry in uses {
                    collected.push((*entry.key(), *entry.value()));
                }
            }
        }
        for (u, d) in collected {
            symbols.record_type_use(u, d);
        }
    }
    SemanticResult {
        symbols,
        units: unit_semas,
    }
}

fn analyze_scope<U: std::borrow::Borrow<CompilationUnit> + Sync>(
    units: &[U],
    files: &[SourceFile],
    mut symbols: SymbolTable,
    version: SourceVersion,
    lint: &LintOptions,
    deprecation: bool,
    diagnostics: &mut DiagnosticBag,
) -> SemanticResult {
    // Phase 1: Enter all source types and import scopes.
    enter::enter_scoped_types(units, files, &mut symbols, version, diagnostics);

    // Phase 2: Resolve headers (type params, supertypes, fields, methods, constructors).
    enter::resolve_headers(units, files, &mut symbols, diagnostics);

    // Precompute per-class member lookup indices and flattened erased ancestor sets before Phases 3-5.
    symbols.finalize_phase2();

    // Validate all import declarations (including unused imports) once all source/binary symbols exist.
    enter::validate_imports(units, &mut symbols, diagnostics);

    // Phase 3: Check hierarchies, overrides, sealed rules, and compute bridge methods.
    hierarchy_check::check_hierarchies(&mut symbols, diagnostics);

    // Phase 4 & 5: Parallel body type-checking + control-flow analysis!
    #[cfg(not(target_family = "wasm"))]
    let per_unit: Vec<(UnitSema, DiagnosticBag)> = {
        use rayon::prelude::*;
        if units.len() >= 4 {
            crate::driver::run_parallel(|| {
                units
                    .par_iter()
                    .map(|unit_ref| {
                        let unit = unit_ref.borrow();
                        let file = find_file(files, unit.file_id);
                        let (sema, mut bag) = check::check_unit_with_lint(
                            unit,
                            file,
                            &symbols,
                            version,
                            lint,
                            deprecation,
                        );
                        flow::check_flow_with_lint(unit, file, &sema, &symbols, lint, &mut bag);
                        inspections::check_inspections(unit, file, &sema, &symbols, lint, &mut bag);
                        (sema, bag)
                    })
                    .collect()
            })
        } else {
            units
                .iter()
                .map(|unit_ref| {
                    let unit = unit_ref.borrow();
                    let file = find_file(files, unit.file_id);
                    let (sema, mut bag) = check::check_unit_with_lint(
                        unit,
                        file,
                        &symbols,
                        version,
                        lint,
                        deprecation,
                    );
                    flow::check_flow_with_lint(unit, file, &sema, &symbols, lint, &mut bag);
                    inspections::check_inspections(unit, file, &sema, &symbols, lint, &mut bag);
                    (sema, bag)
                })
                .collect()
        }
    };

    #[cfg(target_family = "wasm")]
    let per_unit: Vec<(UnitSema, DiagnosticBag)> = units
        .iter()
        .map(|unit_ref| {
            let unit = unit_ref.borrow();
            let file = find_file(files, unit.file_id);
            let (sema, mut bag) =
                check::check_unit_with_lint(unit, file, &symbols, version, lint, deprecation);
            flow::check_flow_with_lint(unit, file, &sema, &symbols, lint, &mut bag);
            inspections::check_inspections(unit, file, &sema, &symbols, lint, &mut bag);
            (sema, bag)
        })
        .collect();

    let mut unit_semas = Vec::with_capacity(per_unit.len());
    for (sema, bag) in per_unit {
        apply_anon_super_overrides(&mut symbols, &sema);
        unit_semas.push(sema);
        diagnostics.extend(bag.into_vec());
    }

    SemanticResult {
        symbols,
        units: unit_semas,
    }
}

fn find_file(files: &[SourceFile], id: crate::span::FileId) -> &SourceFile {
    files
        .get(id.index())
        .filter(|f| f.id == id)
        .or_else(|| files.iter().find(|f| f.id == id))
        .unwrap_or_else(|| {
            // Unreachable when callers pass matching `files`; safe fallback if synthetic.
            static FALLBACK: std::sync::OnceLock<SourceFile> = std::sync::OnceLock::new();
            FALLBACK
                .get_or_init(|| SourceFile::new(crate::span::FileId::SYNTHETIC, "Unknown.java", ""))
        })
}
