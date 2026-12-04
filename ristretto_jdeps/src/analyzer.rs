//! Core dependency graph analyzer supporting archive resolution, filtering, transitive
//! recursion, module dependency listing & reduction, `--check`, `--generate-module-info`, and
//! `-I` / `--inverse`.

use crate::descriptor::package_of;
use crate::error::Result;
use crate::extractor::{ExtractedClass, extract_bytes, extract_class};
use crate::jdk::{compact_profile_for_package, suggested_replacement};
use crate::model::{
    AnalysisMode, AnalysisOptions, ArchiveAnalysis, ClassDependency, DependencyReport,
    DependencyTarget, FilterScope, JdkInternalWarning, ModuleCheckResult, ModuleInfoSuggestion,
    PackageDependency, SuggestedRequires, TargetKind,
};
use crate::module_info::{ModuleDescriptor, ModuleIndex, derive_automatic_module_name};
use indexmap::IndexMap;
use regex::Regex;
use ristretto_classfile::ClassFile;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// An in-memory archive (JAR, directory, single `.class` file, or JPMS module) passed to
/// [`Analyzer::analyze`].
#[derive(Clone, Debug, Default)]
pub struct ArchiveInput {
    /// Short display name (e.g., `app.jar`, `out`, `Main.class`, `java.logging`).
    pub name: String,
    /// Optional full path or URI (used in summary lines and DOT comments).
    pub path: Option<String>,
    /// Whether this archive is a primary analysis root (`true`) or a classpath/module-path
    /// dependency library (`false`).
    pub is_root: bool,
    /// Whether this archive is a named JPMS module.
    pub is_module: bool,
    /// Explicit `Automatic-Module-Name` manifest attribute, if present.
    pub automatic_module_name: Option<String>,
    /// Parsed classes contained in this archive.
    pub classes: Vec<ExtractedClass>,
    /// Service providers from `META-INF/services/*` (`service -> [impl...]`).
    pub service_providers: BTreeMap<String, Vec<String>>,
    /// Parsed `module-info.class` descriptor, if present.
    pub module_descriptor: Option<ModuleDescriptor>,
}

impl ArchiveInput {
    /// Build a root [`ArchiveInput`] from a slice of `(class_name, class_bytes)` pairs.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if any `.class` payload cannot be parsed.
    pub fn from_class_bytes(name: impl Into<String>, classes: &[(&str, &[u8])]) -> Result<Self> {
        let mut extracted = Vec::with_capacity(classes.len());
        let mut module_descriptor = None;
        for &(_hint, bytes) in classes {
            let cls = extract_bytes(bytes)?;
            if cls.is_module_info {
                module_descriptor = cls.module_descriptor;
            } else {
                extracted.push(cls);
            }
        }
        let is_module = module_descriptor.is_some();
        let archive_name = module_descriptor
            .as_ref()
            .map_or_else(|| name.into(), |d| d.name.clone());
        Ok(Self {
            name: archive_name,
            path: None,
            is_root: true,
            is_module,
            automatic_module_name: None,
            classes: extracted,
            service_providers: BTreeMap::new(),
            module_descriptor,
        })
    }

    /// Build a root [`ArchiveInput`] from a slice of parsed [`ClassFile`] references.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if required constant-pool entries cannot be resolved.
    pub fn from_class_files(
        name: impl Into<String>,
        class_files: &[&ClassFile<'_>],
    ) -> Result<Self> {
        let mut extracted = Vec::with_capacity(class_files.len());
        let mut module_descriptor = None;
        for class_file in class_files {
            let cls = extract_class(class_file)?;
            if cls.is_module_info {
                module_descriptor = cls.module_descriptor;
            } else {
                extracted.push(cls);
            }
        }
        let is_module = module_descriptor.is_some();
        let archive_name = module_descriptor
            .as_ref()
            .map_or_else(|| name.into(), |d| d.name.clone());
        Ok(Self {
            name: archive_name,
            path: None,
            is_root: true,
            is_module,
            automatic_module_name: None,
            classes: extracted,
            service_providers: BTreeMap::new(),
            module_descriptor,
        })
    }

    /// Return the module name of this archive if it is a named module.
    #[must_use]
    pub fn module_name(&self) -> Option<&str> {
        if let Some(desc) = &self.module_descriptor {
            Some(desc.name.as_str())
        } else if self.is_module {
            Some(self.name.as_str())
        } else {
            None
        }
    }
}

/// Static bytecode dependency analyzer configured with [`AnalysisOptions`] and a [`ModuleIndex`].
#[derive(Clone, Debug)]
pub struct Analyzer {
    options: AnalysisOptions,
    module_index: ModuleIndex,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new(AnalysisOptions::default())
    }
}

impl Analyzer {
    /// Create a new [`Analyzer`] using the built-in `OpenJDK` [`ModuleIndex`].
    #[must_use]
    pub fn new(options: AnalysisOptions) -> Self {
        Self {
            options,
            module_index: ModuleIndex::builtin_jdk(),
        }
    }

    /// Create a new [`Analyzer`] with an explicit [`ModuleIndex`] (for example, loaded from a
    /// live JDK `lib/modules` `JImage`).
    #[must_use]
    pub fn with_module_index(options: AnalysisOptions, module_index: ModuleIndex) -> Self {
        Self {
            options,
            module_index,
        }
    }

    /// Return a reference to the configured [`AnalysisOptions`].
    #[must_use]
    pub fn options(&self) -> &AnalysisOptions {
        &self.options
    }

    /// Return a reference to the active [`ModuleIndex`].
    #[must_use]
    pub fn module_index(&self) -> &ModuleIndex {
        &self.module_index
    }

    /// Run dependency analysis over the provided [`ArchiveInput`]s and produce a
    /// [`DependencyReport`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Regex`] if any supplied regular expression (`-e`, `-f`, `-include`)
    /// fails to compile.
    pub fn analyze(&self, inputs: &[ArchiveInput]) -> Result<DependencyReport> {
        let filters = CompiledFilters::compile(&self.options)?;

        // Register any modular inputs into a working copy of the module index so transitive
        // reduction and package-to-module resolution see user modules too.
        let mut working_index = self.module_index.clone();
        for input in inputs {
            if let Some(desc) = &input.module_descriptor {
                let mut desc = desc.clone();
                for cls in &input.classes {
                    if !cls.package_name.is_empty() {
                        desc.packages.insert(cls.package_name.clone());
                    }
                }
                working_index.register_module(desc);
            }
        }

        // Build fast lookup maps:
        // - per-archive class sets for intra-archive preference
        // - global class -> first owning ArchiveInput index (preserving classpath order)
        let mut archive_classes: Vec<BTreeSet<&str>> = Vec::with_capacity(inputs.len());
        let mut global_class_owner: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, input) in inputs.iter().enumerate() {
            let mut set = BTreeSet::new();
            for cls in &input.classes {
                set.insert(cls.class_name.as_str());
                global_class_owner
                    .entry(cls.class_name.as_str())
                    .or_insert(idx);
            }
            archive_classes.push(set);
        }

        let ctx = ResolveContext {
            inputs,
            archive_classes: &archive_classes,
            global_class_owner: &global_class_owner,
            module_index: &working_index,
        };

        let mut report = DependencyReport::default();

        match self.options.mode {
            AnalysisMode::Check => {
                report.module_checks = self.run_check_mode(&ctx);
                return Ok(report);
            }
            AnalysisMode::Inverse => {
                let (header, paths) = self.run_inverse_mode(&ctx, &filters);
                report.inverse_header = Some(header);
                report.inverse_paths = paths;
                return Ok(report);
            }
            _ => {}
        }

        // Determine which archives (and which classes within each archive) to analyze.
        let analyzed_order = self.collect_analyzed_archives(&ctx, &filters);

        // Track module dependencies across all analyzed archives for `--list-deps` / `--print-module-deps`.
        let mut all_modules: BTreeSet<String> = BTreeSet::new();
        let mut encapsulated_by_module: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (archive_idx, class_subset) in analyzed_order {
            let Some(input) = inputs.get(archive_idx) else {
                continue;
            };
            let analysis = self.analyze_single_archive(
                archive_idx,
                input,
                class_subset.as_ref(),
                &ctx,
                &filters,
                &mut all_modules,
                &mut encapsulated_by_module,
            );
            report.archives.push(analysis);
        }

        // Populate `--list-deps` / `--list-reduced-deps` / `--print-module-deps` fields.
        if !all_modules.is_empty() || !encapsulated_by_module.is_empty() {
            let reduced_set = working_index.reduce_modules(&all_modules);
            report.module_deps = format_module_dep_entries(&all_modules, &encapsulated_by_module);
            report.reduced_module_deps =
                format_module_dep_entries(&reduced_set, &encapsulated_by_module);
            let mut names = reduced_set;
            for mod_name in encapsulated_by_module.keys() {
                names.insert(mod_name.clone());
            }
            report.module_names = names.into_iter().collect();
        }

        // Populate `--generate-module-info` / `--generate-open-module` suggestions.
        if matches!(
            self.options.mode,
            AnalysisMode::GenerateModuleInfo | AnalysisMode::GenerateOpenModule
        ) {
            let is_open = self.options.mode == AnalysisMode::GenerateOpenModule;
            for (archive_idx, input) in inputs.iter().enumerate() {
                if input.is_root {
                    report.module_suggestions.push(self.build_module_suggestion(
                        archive_idx,
                        input,
                        &ctx,
                        is_open,
                    ));
                }
            }
        }

        Ok(report)
    }

    /// Determine ordered `(archive_idx, optional_class_subset)` work items, supporting `-R`,
    /// `--compile-time`, `-jdkinternals`, and `--list-deps` transitive traversal.
    #[expect(
        clippy::too_many_lines,
        reason = "BFS transitive archive expansion handles compile-time and runtime recursive modes"
    )]
    fn collect_analyzed_archives(
        &self,
        ctx: &ResolveContext<'_>,
        filters: &CompiledFilters,
    ) -> Vec<(usize, Option<BTreeSet<String>>)> {
        let mut selected: IndexMap<usize, Option<BTreeSet<String>>> = IndexMap::new();
        let mut queue: VecDeque<usize> = VecDeque::new();

        // Seed root archives. In `-jdkinternals` mode (without `-include`), OpenJDK analyzes
        // both input archives and classpath archives by default.
        let include_all_as_roots =
            self.options.mode == AnalysisMode::JdkInternals && self.options.include_regex.is_none();

        for (idx, input) in ctx.inputs.iter().enumerate() {
            if input.is_root || include_all_as_roots {
                selected.insert(idx, None);
                queue.push_back(idx);
            }
        }

        if !self.options.is_effectively_recursive() {
            return selected.into_iter().collect();
        }

        let full_archive_recursion = self.options.compile_time
            || matches!(
                self.options.mode,
                AnalysisMode::ListDeps
                    | AnalysisMode::ListReducedDeps
                    | AnalysisMode::PrintModuleDeps
            );

        // Iteratively expand referenced classes in non-root classpath/module-path archives.
        let mut visited_classes: BTreeSet<(usize, String)> = BTreeSet::new();
        while let Some(archive_idx) = queue.pop_front() {
            let Some(input) = ctx.inputs.get(archive_idx) else {
                continue;
            };
            let subset_snapshot: Option<BTreeSet<String>> =
                selected.get(&archive_idx).and_then(Clone::clone);

            for cls in &input.classes {
                if let Some(subset) = &subset_snapshot
                    && !subset.contains(&cls.class_name)
                {
                    continue;
                }
                if !filters.matches_include(&cls.class_name) {
                    continue;
                }
                if self.options.api_only && !cls.is_public_api {
                    continue;
                }
                if !visited_classes.insert((archive_idx, cls.class_name.clone())) {
                    continue;
                }
                let deps = if self.options.api_only {
                    &cls.api_dependencies
                } else {
                    &cls.dependencies
                };
                for target_class in deps {
                    if target_class == &cls.class_name {
                        continue;
                    }
                    let Some(&target_archive_idx) =
                        ctx.global_class_owner.get(target_class.as_str())
                    else {
                        continue;
                    };
                    if target_archive_idx == archive_idx {
                        if let Some(Some(set)) = selected.get_mut(&archive_idx)
                            && set.insert(target_class.clone())
                        {
                            queue.push_back(archive_idx);
                        }
                        continue;
                    }
                    // Skip system modules from recursive class expansion unless explicitly a root.
                    let Some(target_input) = ctx.inputs.get(target_archive_idx) else {
                        continue;
                    };
                    if target_input
                        .module_descriptor
                        .as_ref()
                        .is_some_and(|d| d.is_system)
                    {
                        continue;
                    }
                    // Apply `-p`/`-e`/`-f` filter before expanding in `-R` mode.
                    let target_pkg = package_of(target_class);
                    let target_kind = ctx.resolve_target(
                        archive_idx,
                        input.module_name(),
                        target_class,
                        target_pkg,
                    );
                    if !filters.matches_target(target_class, target_pkg, &target_kind, true) {
                        continue;
                    }

                    if full_archive_recursion {
                        if !selected.contains_key(&target_archive_idx) {
                            selected.insert(target_archive_idx, None);
                            queue.push_back(target_archive_idx);
                        }
                    } else {
                        match selected.get_mut(&target_archive_idx) {
                            None => {
                                let mut set = BTreeSet::new();
                                set.insert(target_class.clone());
                                selected.insert(target_archive_idx, Some(set));
                                queue.push_back(target_archive_idx);
                            }
                            Some(Some(set)) => {
                                if set.insert(target_class.clone()) {
                                    queue.push_back(target_archive_idx);
                                }
                            }
                            Some(None) => {}
                        }
                    }
                }
            }
        }

        selected.into_iter().collect()
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "internal per-archive analysis helper passing shared context and accumulators"
    )]
    fn analyze_single_archive(
        &self,
        archive_idx: usize,
        input: &ArchiveInput,
        class_subset: Option<&BTreeSet<String>>,
        ctx: &ResolveContext<'_>,
        filters: &CompiledFilters,
        all_modules: &mut BTreeSet<String>,
        encapsulated_by_module: &mut BTreeMap<String, BTreeSet<String>>,
    ) -> ArchiveAnalysis {
        let origin_module = input.module_name();
        let mut class_deps_map: BTreeMap<(String, String), ClassDependency> = BTreeMap::new();
        let mut pkg_deps_map: BTreeMap<(String, String, String), PackageDependency> =
            BTreeMap::new();
        let mut summary_map: BTreeMap<String, TargetKind> = BTreeMap::new();
        let mut jdk_internals_map: BTreeMap<(String, String), JdkInternalWarning> = BTreeMap::new();
        let mut missing_map: BTreeMap<(String, String), ClassDependency> = BTreeMap::new();
        let mut packages = BTreeSet::new();
        let mut analyzed_class_count = 0usize;

        let is_list_mode = matches!(
            self.options.mode,
            AnalysisMode::ListDeps | AnalysisMode::ListReducedDeps | AnalysisMode::PrintModuleDeps
        );
        let is_class_level = self.options.is_class_level();

        for cls in &input.classes {
            if !cls.package_name.is_empty() {
                packages.insert(cls.package_name.clone());
            }
            if let Some(subset) = class_subset
                && !subset.contains(&cls.class_name)
            {
                continue;
            }
            if !filters.matches_include(&cls.class_name) {
                continue;
            }
            if self.options.api_only && !cls.is_public_api {
                continue;
            }
            analyzed_class_count += 1;

            let dep_set = if self.options.api_only {
                &cls.api_dependencies
            } else {
                &cls.dependencies
            };

            for target_class in dep_set {
                if target_class == &cls.class_name {
                    continue;
                }
                let target_package = package_of(target_class);
                let target_kind =
                    ctx.resolve_target(archive_idx, origin_module, target_class, target_package);

                // Always track missing dependencies for `--list-deps` / `--missing-deps`.
                let profile = self
                    .options
                    .show_profile
                    .then(|| compact_profile_for_package(target_package).map(str::to_string))
                    .flatten();
                let dep_target = DependencyTarget {
                    kind: target_kind.clone(),
                    profile,
                };
                let is_api = cls.api_dependencies.contains(target_class);

                let class_dep = ClassDependency {
                    origin_class: cls.class_name.clone(),
                    origin_package: cls.package_name.clone(),
                    target_class: target_class.clone(),
                    target_package: target_package.to_string(),
                    target: dep_target.clone(),
                    is_api,
                };

                if target_kind.is_not_found() {
                    missing_map
                        .entry((cls.class_name.clone(), target_class.clone()))
                        .or_insert_with(|| class_dep.clone());
                }

                // Track module dependencies for `--list-deps` / `--list-reduced-deps` / `--print-module-deps`.
                if let Some(mod_name) = target_kind.module_name()
                    && origin_module != Some(mod_name)
                {
                    all_modules.insert(mod_name.to_string());
                    if ctx.module_index.is_package_encapsulated(
                        mod_name,
                        target_package,
                        origin_module,
                    ) {
                        encapsulated_by_module
                            .entry(mod_name.to_string())
                            .or_default()
                            .insert(target_package.to_string());
                    }
                }

                // Track JDK internal warnings unconditionally so programmatic callers can inspect
                // `report.jdk_internal_warnings()` in any mode.
                if let TargetKind::JdkInternal { module } = &target_kind {
                    jdk_internals_map
                        .entry((cls.class_name.clone(), target_class.clone()))
                        .or_insert_with(|| JdkInternalWarning {
                            origin_archive: input.name.clone(),
                            origin_class: cls.class_name.clone(),
                            target_class: target_class.clone(),
                            target_module: module.clone(),
                            replacement: suggested_replacement(target_class).to_string(),
                        });
                }

                // Mode-specific filtering for printed dependency edges.
                if self.options.mode == AnalysisMode::JdkInternals && !target_kind.is_jdk_internal()
                {
                    continue;
                }
                if self.options.mode == AnalysisMode::MissingDeps && !target_kind.is_not_found() {
                    continue;
                }

                // Scope filter (`-filter:package`, `-filter:archive`, `-filter:module`, `-filter:none`).
                if !is_list_mode
                    && !matches!(
                        self.options.mode,
                        AnalysisMode::JdkInternals | AnalysisMode::MissingDeps
                    )
                    && self.is_filtered_by_scope(
                        &cls.package_name,
                        target_package,
                        input,
                        &target_kind,
                    )
                {
                    continue;
                }

                // Explicit inclusion/exclusion filters (`-p`, `-e`, `--require`, `-f`).
                if !filters.matches_target(
                    target_class,
                    target_package,
                    &target_kind,
                    is_class_level,
                ) {
                    continue;
                }

                // Update summary target (exclude self-archive unless explicit target filter active).
                let is_self_archive = match &target_kind {
                    TargetKind::Archive { name, .. } => name == &input.name,
                    TargetKind::Module { name } => origin_module == Some(name.as_str()),
                    TargetKind::JdkInternal { .. } | TargetKind::NotFound => false,
                };
                if !is_self_archive || self.options.has_target_filter() {
                    let summary_kind = target_kind.into_summary_kind();
                    summary_map
                        .entry(summary_kind.sort_key().to_string())
                        .or_insert(summary_kind);
                }

                class_deps_map
                    .entry((cls.class_name.clone(), target_class.clone()))
                    .or_insert(class_dep);

                let loc_key = dep_target.formatted_location(self.options.show_profile);
                pkg_deps_map
                    .entry((
                        cls.package_name.clone(),
                        target_package.to_string(),
                        loc_key,
                    ))
                    .or_insert_with(|| PackageDependency {
                        origin_package: cls.package_name.clone(),
                        target_package: target_package.to_string(),
                        target: dep_target,
                    });
            }
        }

        // Also record `module-info.class` `uses` / `provides` for list modes if present.
        if let Some(desc) = &input.module_descriptor {
            for svc in &desc.uses {
                let pkg = package_of(svc);
                if let Some(owner) = ctx.module_index.package_owner(pkg)
                    && origin_module != Some(owner)
                {
                    all_modules.insert(owner.to_string());
                }
            }
        }

        ArchiveAnalysis {
            name: input.name.clone(),
            path: input.path.clone(),
            module_name: origin_module.map(str::to_string),
            is_module: input.is_module,
            class_count: analyzed_class_count,
            summary_targets: summary_map.into_values().collect(),
            package_dependencies: pkg_deps_map.into_values().collect(),
            class_dependencies: class_deps_map.into_values().collect(),
            jdk_internals: jdk_internals_map.into_values().collect(),
            missing_dependencies: missing_map.into_values().collect(),
            packages,
            service_providers: input.service_providers.clone(),
            module_descriptor: input.module_descriptor.clone(),
        }
    }

    fn is_filtered_by_scope(
        &self,
        origin_package: &str,
        target_package: &str,
        origin_archive: &ArchiveInput,
        target_kind: &TargetKind,
    ) -> bool {
        match self.options.filter_scope {
            FilterScope::Package => origin_package == target_package,
            FilterScope::Archive => match target_kind {
                TargetKind::Archive { name, .. } => name == &origin_archive.name,
                TargetKind::Module { name } => origin_archive.module_name() == Some(name.as_str()),
                TargetKind::JdkInternal { .. } | TargetKind::NotFound => false,
            },
            FilterScope::Module => match (origin_archive.module_name(), target_kind) {
                (Some(om), TargetKind::Module { name }) => om == name,
                (None, TargetKind::Archive { name, .. }) => name == &origin_archive.name,
                _ => false,
            },
            FilterScope::None => false,
        }
    }

    fn build_module_suggestion(
        &self,
        archive_idx: usize,
        input: &ArchiveInput,
        ctx: &ResolveContext<'_>,
        is_open: bool,
    ) -> ModuleInfoSuggestion {
        let module_name = input.module_descriptor.as_ref().map_or_else(
            || derive_automatic_module_name(&input.name, input.automatic_module_name.as_deref()),
            |desc| desc.name.clone(),
        );

        let mut required_plain: BTreeSet<String> = BTreeSet::new();
        let mut required_transitive: BTreeSet<String> = BTreeSet::new();
        let mut exports: BTreeSet<String> = BTreeSet::new();

        for cls in &input.classes {
            if !cls.package_name.is_empty() {
                exports.insert(cls.package_name.clone());
            }
            for target_class in &cls.dependencies {
                if target_class == &cls.class_name {
                    continue;
                }
                let target_pkg = package_of(target_class);
                let target_kind =
                    ctx.resolve_target(archive_idx, Some(&module_name), target_class, target_pkg);
                let req_mod = match &target_kind {
                    TargetKind::Module { name } => Some(name.clone()),
                    TargetKind::JdkInternal { module } => Some(module.clone()),
                    TargetKind::Archive { name, .. } if name != &input.name => {
                        let auto = ctx
                            .inputs
                            .iter()
                            .find(|i| i.name == *name)
                            .and_then(|i| i.automatic_module_name.as_deref());
                        Some(derive_automatic_module_name(name, auto))
                    }
                    _ => None,
                };
                if let Some(m) = req_mod
                    && m != module_name
                    && m != "java.base"
                {
                    if cls.api_dependencies.contains(target_class) {
                        required_transitive.insert(m);
                    } else {
                        required_plain.insert(m);
                    }
                }
            }
        }

        // Any module already required transitively does not need a duplicate plain require.
        for trans in &required_transitive {
            required_plain.remove(trans);
        }

        // Remove plain requires that are already implied via `requires transitive` of another
        // required module.
        let mut all_req: BTreeSet<String> = required_transitive
            .iter()
            .chain(required_plain.iter())
            .cloned()
            .collect();
        let reduced = ctx.module_index.reduce_modules(&all_req);
        // Always keep direct `requires transitive` edges, and prune implied plain requires.
        all_req.retain(|m| required_transitive.contains(m) || reduced.contains(m));

        let mut requires: Vec<SuggestedRequires> = all_req
            .into_iter()
            .map(|m| {
                let is_transitive = required_transitive.contains(&m);
                SuggestedRequires {
                    module: m,
                    is_transitive,
                    is_static: false,
                    is_mandated: false,
                }
            })
            .collect();
        requires.sort_by(|a, b| a.module.cmp(&b.module));

        let provides = input
            .service_providers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let _ = self;
        ModuleInfoSuggestion {
            module_name,
            is_open,
            requires,
            exports: if is_open {
                Vec::new()
            } else {
                exports.into_iter().collect()
            },
            provides,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "compares declared module descriptor against analyzed and reduced graphs"
    )]
    fn run_check_mode(&self, ctx: &ResolveContext<'_>) -> Vec<ModuleCheckResult> {
        let mut results = Vec::new();
        for (archive_idx, input) in ctx.inputs.iter().enumerate() {
            if !input.is_root {
                continue;
            }
            let Some(desc) = &input.module_descriptor else {
                continue;
            };
            let mod_name = &desc.name;
            let mut needed_plain: BTreeSet<String> = BTreeSet::new();
            let mut needed_transitive: BTreeSet<String> = BTreeSet::new();

            for cls in &input.classes {
                let cls_in_exported_pkg = desc.is_unconditionally_exported(&cls.package_name);
                for target_class in &cls.dependencies {
                    if target_class == &cls.class_name {
                        continue;
                    }
                    let target_pkg = package_of(target_class);
                    let target_kind =
                        ctx.resolve_target(archive_idx, Some(mod_name), target_class, target_pkg);
                    if let Some(target_mod) = target_kind.module_name()
                        && target_mod != mod_name
                    {
                        if target_mod == "java.base" {
                            continue;
                        }
                        if cls_in_exported_pkg && cls.api_dependencies.contains(target_class) {
                            needed_transitive.insert(target_mod.to_string());
                        } else {
                            needed_plain.insert(target_mod.to_string());
                        }
                    }
                }
            }

            // Preserve declared `requires transitive` on aggregator modules (like `java.se`) that
            // have no classes of their own, or declared `requires static`.
            if input.classes.is_empty() {
                for req in &desc.requires {
                    if req.module != "java.base" {
                        if req.is_transitive {
                            needed_transitive.insert(req.module.clone());
                        } else {
                            needed_plain.insert(req.module.clone());
                        }
                    }
                }
            }

            for trans in &needed_transitive {
                needed_plain.remove(trans);
            }

            let mut suggested_requires = Vec::new();
            if mod_name != "java.base" {
                suggested_requires.push(SuggestedRequires {
                    module: "java.base".to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: true,
                });
            }
            let mut all_needed: BTreeSet<String> = needed_transitive
                .iter()
                .chain(needed_plain.iter())
                .cloned()
                .collect();
            for m in &all_needed {
                suggested_requires.push(SuggestedRequires {
                    module: m.clone(),
                    is_transitive: needed_transitive.contains(m),
                    is_static: false,
                    is_mandated: false,
                });
            }
            suggested_requires.sort_by(|a, b| a.module.cmp(&b.module));

            // Compute transitive reduced graph.
            let reduced_set = ctx.module_index.reduce_modules(&all_needed);
            all_needed.retain(|m| needed_transitive.contains(m) || reduced_set.contains(m));

            let mut reduced_requires = Vec::new();
            if mod_name != "java.base" {
                reduced_requires.push(SuggestedRequires {
                    module: "java.base".to_string(),
                    is_transitive: false,
                    is_static: false,
                    is_mandated: true,
                });
            }
            for m in &all_needed {
                reduced_requires.push(SuggestedRequires {
                    module: m.clone(),
                    is_transitive: needed_transitive.contains(m),
                    is_static: false,
                    is_mandated: false,
                });
            }
            reduced_requires.sort_by(|a, b| a.module.cmp(&b.module));

            // Check for unused qualified exports against any loaded target modules.
            let mut unused_qualified_exports = Vec::new();
            for exp in &desc.exports {
                if exp.targets.is_empty() {
                    continue;
                }
                let mut unused_targets = Vec::new();
                for target_mod in &exp.targets {
                    if let Some(target_input) = ctx
                        .inputs
                        .iter()
                        .find(|inp| inp.module_name() == Some(target_mod.as_str()))
                    {
                        let used = target_input.classes.iter().any(|c| {
                            c.dependencies
                                .iter()
                                .any(|dep| package_of(dep) == exp.package)
                        });
                        if !used {
                            unused_targets.push(target_mod.clone());
                        }
                    }
                }
                if !unused_targets.is_empty() {
                    unused_targets.sort();
                    unused_qualified_exports.push((exp.package.clone(), unused_targets));
                }
            }
            unused_qualified_exports.sort_by(|a, b| a.0.cmp(&b.0));

            let location = desc
                .location
                .clone()
                .or_else(|| input.path.clone())
                .unwrap_or_else(|| format!("jrt:/{mod_name}"));

            let mut declared_requires = desc.requires.clone();
            declared_requires.sort_by(|a, b| a.module.cmp(&b.module));

            results.push(ModuleCheckResult {
                module_name: mod_name.clone(),
                location,
                declared_requires,
                suggested_requires,
                reduced_requires,
                unused_qualified_exports,
            });
        }
        let _ = self;
        results
    }

    #[expect(
        clippy::too_many_lines,
        reason = "builds reverse adjacency graph and enumerates inverse transitive chains"
    )]
    fn run_inverse_mode(
        &self,
        ctx: &ResolveContext<'_>,
        filters: &CompiledFilters,
    ) -> (String, Vec<Vec<String>>) {
        let header = if !self.options.filter_requires.is_empty() {
            format!(
                "Inverse transitive dependences on [{}]",
                self.options.filter_requires.join(", ")
            )
        } else if !self.options.filter_packages.is_empty() {
            format!(
                "Inverse transitive dependences matching packages [{}]",
                self.options.filter_packages.join(", ")
            )
        } else if let Some(regex) = &self.options.filter_regex {
            format!("Inverse transitive dependences matching [{regex}]")
        } else {
            "Inverse transitive dependences".to_string()
        };

        // Build reverse adjacency graph: `target_name -> set of dependent archive/module names`.
        let mut reverse_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut matched_roots: BTreeSet<String> = BTreeSet::new();

        // 1. Add module descriptor edges from the module index when `--require` is used.
        if !self.options.filter_requires.is_empty() {
            for desc in ctx.module_index.modules() {
                for req in &desc.requires {
                    if req.module != desc.name {
                        reverse_edges
                            .entry(req.module.clone())
                            .or_default()
                            .insert(desc.name.clone());
                    }
                }
            }
            for req in &self.options.filter_requires {
                matched_roots.insert(req.clone());
            }
        }

        // 2. Add edges from analyzed archives.
        for (archive_idx, input) in ctx.inputs.iter().enumerate() {
            let origin_name = input
                .module_name()
                .map_or_else(|| input.name.clone(), str::to_string);
            for cls in &input.classes {
                if !filters.matches_include(&cls.class_name) {
                    continue;
                }
                if self.options.api_only && !cls.is_public_api {
                    continue;
                }
                let dep_set = if self.options.api_only {
                    &cls.api_dependencies
                } else {
                    &cls.dependencies
                };
                for target_class in dep_set {
                    if target_class == &cls.class_name {
                        continue;
                    }
                    let target_pkg = package_of(target_class);
                    let target_kind = ctx.resolve_target(
                        archive_idx,
                        input.module_name(),
                        target_class,
                        target_pkg,
                    );
                    let target_node = match &target_kind {
                        TargetKind::Archive { name, .. } | TargetKind::Module { name } => {
                            name.clone()
                        }
                        TargetKind::JdkInternal { module } => module.clone(),
                        TargetKind::NotFound => continue,
                    };
                    if target_node != origin_name {
                        reverse_edges
                            .entry(target_node.clone())
                            .or_default()
                            .insert(origin_name.clone());
                    }
                    if filters.matches_target(target_class, target_pkg, &target_kind, false) {
                        matched_roots.insert(target_node);
                    }
                }
            }
        }

        // BFS to enumerate all maximal simple inverse paths from each matched root.
        let mut paths: Vec<Vec<String>> = Vec::new();
        for root in matched_roots {
            let mut queue: VecDeque<Vec<String>> = VecDeque::new();
            queue.push_back(vec![root]);
            while let Some(path) = queue.pop_front() {
                let Some(last) = path.last() else {
                    continue;
                };
                let nexts: Vec<String> = reverse_edges
                    .get(last)
                    .into_iter()
                    .flatten()
                    .filter(|next| !path.contains(next))
                    .cloned()
                    .collect();
                if nexts.is_empty() {
                    if path.len() > 1 {
                        paths.push(path);
                    }
                } else {
                    for next in nexts {
                        let mut extended = path.clone();
                        extended.push(next);
                        queue.push_back(extended);
                    }
                }
            }
        }

        paths.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        paths.dedup();
        (header, paths)
    }
}

fn format_module_dep_entries(
    modules: &BTreeSet<String>,
    encapsulated: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let mut entries = BTreeSet::new();
    for module in modules {
        if let Some(pkgs) = encapsulated.get(module)
            && !pkgs.is_empty()
        {
            for pkg in pkgs {
                entries.insert(format!("{module}/{pkg}"));
            }
        } else {
            entries.insert(module.clone());
        }
    }
    for (module, pkgs) in encapsulated {
        for pkg in pkgs {
            entries.insert(format!("{module}/{pkg}"));
        }
    }
    entries.into_iter().collect()
}

struct ResolveContext<'a> {
    inputs: &'a [ArchiveInput],
    archive_classes: &'a [BTreeSet<&'a str>],
    global_class_owner: &'a BTreeMap<&'a str, usize>,
    module_index: &'a ModuleIndex,
}

impl ResolveContext<'_> {
    fn resolve_target(
        &self,
        origin_archive_idx: usize,
        origin_module: Option<&str>,
        target_class: &str,
        target_package: &str,
    ) -> TargetKind {
        // 1. Prefer the origin archive itself if it defines the class.
        if self
            .archive_classes
            .get(origin_archive_idx)
            .is_some_and(|set| set.contains(target_class))
            && let Some(origin_input) = self.inputs.get(origin_archive_idx)
        {
            return archive_to_target_kind(origin_input);
        }

        // 2. Check other loaded archives (classpath & module-path).
        if let Some(&owner_idx) = self.global_class_owner.get(target_class)
            && let Some(owner_input) = self.inputs.get(owner_idx)
        {
            return archive_to_target_kind(owner_input);
        }

        // 3. Check JPMS module index (JDK system modules and loaded application modules).
        if let Some(owner_module) = self.module_index.package_owner(target_package) {
            if self
                .module_index
                .is_jdk_internal(target_package, origin_module)
            {
                return TargetKind::JdkInternal {
                    module: owner_module.to_string(),
                };
            }
            return TargetKind::Module {
                name: owner_module.to_string(),
            };
        }

        TargetKind::NotFound
    }
}

fn archive_to_target_kind(input: &ArchiveInput) -> TargetKind {
    if let Some(mod_name) = input.module_name() {
        TargetKind::Module {
            name: mod_name.to_string(),
        }
    } else {
        TargetKind::Archive {
            name: input.name.clone(),
            path: input.path.clone(),
        }
    }
}

struct CompiledFilters {
    packages: BTreeSet<String>,
    include_target_regex: Option<Regex>,
    requires: BTreeSet<String>,
    exclude_regex: Option<Regex>,
    include_class_regex: Option<Regex>,
}

impl CompiledFilters {
    fn compile(options: &AnalysisOptions) -> Result<Self> {
        let include_target_regex = options
            .filter_regex
            .as_deref()
            .map(compile_full_or_partial_regex)
            .transpose()?;
        let exclude_regex = options
            .exclude_regex
            .as_deref()
            .map(compile_full_or_partial_regex)
            .transpose()?;
        let include_class_regex = options
            .include_regex
            .as_deref()
            .map(compile_full_or_partial_regex)
            .transpose()?;

        Ok(Self {
            packages: options.filter_packages.iter().cloned().collect(),
            include_target_regex,
            requires: options.filter_requires.iter().cloned().collect(),
            exclude_regex,
            include_class_regex,
        })
    }

    fn matches_include(&self, origin_class: &str) -> bool {
        self.include_class_regex
            .as_ref()
            .is_none_or(|re| re.is_match(origin_class))
    }

    fn matches_target(
        &self,
        target_class: &str,
        target_package: &str,
        target_kind: &TargetKind,
        class_level: bool,
    ) -> bool {
        let candidate = if class_level {
            target_class
        } else {
            target_package
        };

        // Exclusion filter (`-f` / `-filter`) always applies.
        if let Some(re) = &self.exclude_regex
            && (re.is_match(candidate) || re.is_match(target_package))
        {
            return false;
        }

        // Inclusion filters (`-p`, `-e`, `--require` are mutually exclusive).
        if !self.packages.is_empty() {
            return self.packages.contains(target_package);
        }
        if let Some(re) = &self.include_target_regex {
            return re.is_match(candidate) || re.is_match(target_class);
        }
        if !self.requires.is_empty() {
            return target_kind
                .module_name()
                .is_some_and(|m| self.requires.contains(m));
        }

        true
    }
}

/// Compile a Java-style `Pattern.matches` regex (anchored to match the whole string, matching
/// `OpenJDK` `jdeps` behavior for `-e 'java\..*'`, `-f 'java\..*'`, `-include 'p1\..*'`).
fn compile_full_or_partial_regex(pattern: &str) -> Result<Regex> {
    let anchored = format!("^(?:{pattern})$");
    Ok(Regex::new(&anchored)?)
}
