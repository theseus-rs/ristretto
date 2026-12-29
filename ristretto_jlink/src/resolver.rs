//! JPMS module graph resolution, service binding, split-package checking, and cycle detection.

use crate::error::{Error, Result};
use crate::source::{ModuleDiscovery, ModuleSource};
use indexmap::IndexMap;
use ristretto_classfile::attributes::RequiresFlags;
use ristretto_jmod::WarnIfResolved;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Special `--add-modules` token adding all observable modules on the module path as roots.
pub const ALL_MODULE_PATH: &str = "ALL-MODULE-PATH";

/// Resolved service provider binding (`<provider> provides <service> used by <users>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceBinding {
    /// Module providing the service implementation.
    pub provider_module: String,
    /// Dotted Java service interface or abstract class name.
    pub service: String,
    /// Resolved modules declaring `uses <service>` (sorted lexicographically).
    pub used_by: Vec<String>,
}

/// Service provider suggestion produced by `--suggest-providers`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuggestedProvider {
    /// Observable module declaring `provides <service>`.
    pub provider_module: String,
    /// Dotted Java service type name.
    pub service: String,
    /// Modules declaring `uses <service>` (empty if none among the inspected set).
    pub used_by: Vec<String>,
}

/// Resolved JPMS module graph ready for runtime image assembly.
#[derive(Clone, Debug)]
pub struct ModuleGraph {
    /// Resolved module names in deterministic topological order (`java.base` first,
    /// dependencies before dependents).
    pub modules: Vec<String>,
    /// Resolved [`ModuleSource`] entries in the same topological order as [`Self::modules`].
    pub sources: IndexMap<String, ModuleSource>,
    /// Directed `requires` edges among resolved modules (`module -> required modules`).
    pub requires_edges: BTreeMap<String, BTreeSet<String>>,
    /// Active service provider bindings among resolved modules.
    pub service_bindings: Vec<ServiceBinding>,
    /// Diagnostic warnings emitted for modules carrying `ModuleResolution` warning flags.
    pub warnings: Vec<String>,
}

impl ModuleGraph {
    /// Resolve a JPMS module graph from discovered modules and resolution options.
    ///
    /// Implements `OpenJDK` `jlink` / JPMS resolution semantics:
    /// - Computes the observable module universe (applying `--limit-modules` when non-empty)
    /// - Resolves root modules from `add_modules` (including `ALL-MODULE-PATH`)
    /// - Computes transitive closure of non-static `requires` directives (plus implicit `java.base`)
    /// - Optionally binds observable service providers (`--bind-services`) to fixed point
    /// - Detects cycles (`Error::ModuleCycle`) and split packages (`Error::SplitPackage`)
    /// - Produces a deterministic topological ordering with `java.base` first
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoRootModules`], [`Error::ModuleNotFound`], [`Error::AutomaticModule`],
    /// [`Error::ModuleCycle`], or [`Error::SplitPackage`] when resolution fails.
    pub fn resolve(
        discovery: &ModuleDiscovery,
        add_modules: &[String],
        limit_modules: &[String],
        bind_services: bool,
    ) -> Result<Self> {
        if add_modules.is_empty() {
            return Err(Error::NoRootModules);
        }

        // Determine explicit root names (excluding ALL-MODULE-PATH).
        let mut add_all_module_path = false;
        let mut explicit_roots: Vec<String> = Vec::new();
        for name in add_modules {
            if name == ALL_MODULE_PATH {
                add_all_module_path = true;
            } else if !explicit_roots.contains(name) {
                explicit_roots.push(name.clone());
            }
        }

        // Compute observable module universe when `--limit-modules` is specified.
        // Per JPMS / OpenJDK jlink: observable = transitive closure of (limit_modules U explicit_roots).
        let observable: BTreeSet<String> = if limit_modules.is_empty() {
            discovery.modules.keys().cloned().collect()
        } else {
            let mut seeds: Vec<String> =
                Vec::with_capacity(limit_modules.len() + explicit_roots.len());
            for m in limit_modules {
                ensure_module_exists(discovery, m, None)?;
                seeds.push(m.clone());
            }
            for m in &explicit_roots {
                ensure_module_exists(discovery, m, None)?;
                seeds.push(m.clone());
            }
            transitive_requires_closure(discovery, &seeds, None)?
        };

        // Assemble final root set.
        let mut roots: Vec<String> = Vec::new();
        if add_all_module_path {
            for name in &observable {
                roots.push(name.clone());
            }
        }
        for name in &explicit_roots {
            ensure_module_in_universe(discovery, &observable, name, None)?;
            if !roots.contains(name) {
                roots.push(name.clone());
            }
        }

        if roots.is_empty() {
            return Err(Error::NoRootModules);
        }

        // Resolve transitive requires closure.
        let mut resolved = transitive_requires_closure(discovery, &roots, Some(&observable))?;

        // Optionally bind service providers to fixed point (--bind-services).
        if bind_services {
            bind_service_providers(discovery, &observable, &mut resolved)?;
        }

        // Build directed requires adjacency graph among resolved modules.
        let mut requires_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for name in &resolved {
            let Some(src) = discovery.modules.get(name) else {
                continue;
            };
            let edges = requires_edges.entry(name.clone()).or_default();
            for req in &src.description.requires {
                if req.name == *name {
                    return Err(Error::ModuleCycle(vec![name.clone(), name.clone()]));
                }
                if resolved.contains(&req.name) {
                    edges.insert(req.name.clone());
                }
            }
            if name != "java.base" && resolved.contains("java.base") {
                edges.insert("java.base".to_string());
            }
        }

        // Verify acyclicity (3-color DFS) and produce topological order.
        detect_cycles(&requires_edges)?;
        let ordered = topological_order(&resolved, &requires_edges);

        // Verify no split packages across resolved modules.
        check_split_packages(&ordered, discovery)?;

        // Compute active service bindings among resolved modules.
        let service_bindings = compute_service_bindings(&ordered, discovery);

        // Collect ModuleResolution warnings (deprecated / incubating).
        let warnings = collect_resolution_warnings(&ordered, discovery);

        let mut sources = IndexMap::with_capacity(ordered.len());
        for name in &ordered {
            if let Some(src) = discovery.modules.get(name) {
                sources.insert(name.clone(), src.clone());
            }
        }

        Ok(Self {
            modules: ordered,
            sources,
            requires_edges,
            service_bindings,
            warnings,
        })
    }

    /// Return `true` if `module` is present in this resolved graph.
    #[must_use]
    pub fn contains(&self, module: &str) -> bool {
        self.sources.contains_key(module)
    }

    /// Look up a resolved [`ModuleSource`] by module name.
    #[must_use]
    pub fn get(&self, module: &str) -> Option<&ModuleSource> {
        self.sources.get(module)
    }
}

/// Suggest service provider modules from `discovery` matching optional service type names
/// (`--suggest-providers [<name>,...]`).
///
/// When `services` is empty, suggests providers for all services used by `root_modules` (or all
/// observable modules if `root_modules` is empty). When `services` is non-empty, suggests all
/// observable providers implementing any of the requested service types.
#[must_use]
pub fn suggest_providers(
    discovery: &ModuleDiscovery,
    services: &[String],
    root_modules: &[String],
    limit_modules: &[String],
) -> Vec<SuggestedProvider> {
    let observable: BTreeSet<String> = if limit_modules.is_empty() {
        discovery.modules.keys().cloned().collect()
    } else {
        transitive_requires_closure(discovery, limit_modules, None)
            .unwrap_or_else(|_| discovery.modules.keys().cloned().collect())
    };

    // Map service -> modules that declare `uses <service>`.
    let mut service_users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let user_scope: BTreeSet<String> = if root_modules.is_empty() {
        observable.clone()
    } else {
        transitive_requires_closure(discovery, root_modules, Some(&observable))
            .unwrap_or_else(|_| observable.clone())
    };

    for mod_name in &user_scope {
        if let Some(src) = discovery.modules.get(mod_name) {
            for svc in &src.description.uses {
                service_users
                    .entry(svc.clone())
                    .or_default()
                    .insert(mod_name.clone());
            }
        }
    }

    let requested: BTreeSet<&str> = services.iter().map(String::as_str).collect();
    let mut suggestions = Vec::new();

    for mod_name in &observable {
        let Some(src) = discovery.modules.get(mod_name) else {
            continue;
        };
        for prov in &src.description.provides {
            let include = if requested.is_empty() {
                service_users.contains_key(&prov.service)
            } else {
                requested.contains(prov.service.as_str())
            };
            if include {
                let used_by = service_users
                    .get(&prov.service)
                    .map_or_default(|set| set.iter().cloned().collect());
                suggestions.push(SuggestedProvider {
                    provider_module: mod_name.clone(),
                    service: prov.service.clone(),
                    used_by,
                });
            }
        }
    }

    suggestions.sort_by(|a, b| {
        a.provider_module
            .cmp(&b.provider_module)
            .then_with(|| a.service.cmp(&b.service))
    });
    suggestions
}

fn ensure_module_exists(
    discovery: &ModuleDiscovery,
    name: &str,
    required_by: Option<&str>,
) -> Result<()> {
    if discovery.modules.contains_key(name) {
        return Ok(());
    }
    if let Some(auto_path) = discovery.automatic_modules.get(name) {
        return Err(Error::AutomaticModule {
            module: name.to_string(),
            path: auto_path.clone(),
        });
    }
    Err(Error::ModuleNotFound {
        module: name.to_string(),
        required_by: required_by.map(str::to_string),
    })
}

fn ensure_module_in_universe(
    discovery: &ModuleDiscovery,
    observable: &BTreeSet<String>,
    name: &str,
    required_by: Option<&str>,
) -> Result<()> {
    if observable.contains(name) && discovery.modules.contains_key(name) {
        return Ok(());
    }
    if let Some(auto_path) = discovery.automatic_modules.get(name) {
        return Err(Error::AutomaticModule {
            module: name.to_string(),
            path: auto_path.clone(),
        });
    }
    Err(Error::ModuleNotFound {
        module: name.to_string(),
        required_by: required_by.map(str::to_string),
    })
}

fn transitive_requires_closure(
    discovery: &ModuleDiscovery,
    seeds: &[String],
    observable: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();

    for seed in seeds {
        if let Some(obs) = observable {
            ensure_module_in_universe(discovery, obs, seed, None)?;
        } else {
            ensure_module_exists(discovery, seed, None)?;
        }
        if visited.insert(seed.clone()) {
            queue.push_back(seed.clone());
        }
    }

    while let Some(current) = queue.pop_front() {
        let Some(source) = discovery.modules.get(&current) else {
            continue;
        };

        // Every module other than java.base implicitly requires java.base when present.
        let mut required_names: Vec<String> = Vec::new();
        for req in &source.description.requires {
            if req.flags.contains(RequiresFlags::STATIC_PHASE) {
                continue;
            }
            required_names.push(req.name.clone());
        }
        if current != "java.base"
            && !required_names.iter().any(|n| n == "java.base")
            && discovery.modules.contains_key("java.base")
        {
            required_names.push("java.base".to_string());
        }

        for dep in required_names {
            if let Some(obs) = observable {
                ensure_module_in_universe(discovery, obs, &dep, Some(&current))?;
            } else {
                ensure_module_exists(discovery, &dep, Some(&current))?;
            }
            if visited.insert(dep.clone()) {
                queue.push_back(dep);
            }
        }
    }

    Ok(visited)
}

fn bind_service_providers(
    discovery: &ModuleDiscovery,
    observable: &BTreeSet<String>,
    resolved: &mut BTreeSet<String>,
) -> Result<()> {
    // Index observable service providers: service -> provider modules (excluding
    // DO_NOT_RESOLVE_BY_DEFAULT modules per JPMS resolveAndBind).
    let mut providers_by_service: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for mod_name in observable {
        let Some(src) = discovery.modules.get(mod_name) else {
            continue;
        };
        if src
            .description
            .resolution
            .is_some_and(ristretto_jmod::ModuleResolution::do_not_resolve_by_default)
        {
            continue;
        }
        for prov in &src.description.provides {
            providers_by_service
                .entry(prov.service.clone())
                .or_default()
                .push(mod_name.clone());
        }
    }

    let mut processed_services: BTreeSet<String> = BTreeSet::new();
    loop {
        let mut newly_needed_providers: Vec<String> = Vec::new();
        for mod_name in resolved.iter() {
            let Some(src) = discovery.modules.get(mod_name) else {
                continue;
            };
            for service in &src.description.uses {
                if !processed_services.insert(service.clone()) {
                    continue;
                }
                if let Some(providers) = providers_by_service.get(service) {
                    for provider in providers {
                        if !resolved.contains(provider) {
                            newly_needed_providers.push(provider.clone());
                        }
                    }
                }
            }
        }

        if newly_needed_providers.is_empty() {
            break;
        }

        let extra =
            transitive_requires_closure(discovery, &newly_needed_providers, Some(observable))?;
        resolved.extend(extra);
    }

    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Color {
    White,
    Gray,
    Black,
}

fn detect_cycles(edges: &BTreeMap<String, BTreeSet<String>>) -> Result<()> {
    let mut color: BTreeMap<&str, Color> =
        edges.keys().map(|k| (k.as_str(), Color::White)).collect();
    let mut stack: Vec<String> = Vec::new();

    for node in edges.keys() {
        if color.get(node.as_str()).copied() == Some(Color::White) {
            dfs_cycle(node.as_str(), edges, &mut color, &mut stack)?;
        }
    }
    Ok(())
}

fn dfs_cycle<'a>(
    node: &'a str,
    edges: &'a BTreeMap<String, BTreeSet<String>>,
    color: &mut BTreeMap<&'a str, Color>,
    stack: &mut Vec<String>,
) -> Result<()> {
    color.insert(node, Color::Gray);
    stack.push(node.to_string());

    if let Some(neighbors) = edges.get(node) {
        for next in neighbors {
            match color.get(next.as_str()).copied() {
                Some(Color::Gray) => {
                    let start_pos = stack.iter().position(|item| item == next).unwrap_or(0);
                    let mut cycle: Vec<String> = stack
                        .get(start_pos..)
                        .map_or_else(Vec::new, <[String]>::to_vec);
                    cycle.push(next.clone());
                    return Err(Error::ModuleCycle(cycle));
                }
                Some(Color::White) => {
                    dfs_cycle(next.as_str(), edges, color, stack)?;
                }
                Some(Color::Black) | None => {}
            }
        }
    }

    let _ = stack.pop();
    color.insert(node, Color::Black);
    Ok(())
}

/// Deterministic topological order (Kahn's algorithm): dependencies appear before dependents,
/// `java.base` always first when present, ties broken lexicographically.
fn topological_order(
    resolved: &BTreeSet<String>,
    requires_edges: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    // Edge direction for Kahn's: dep -> dependent (so dependencies come out first).
    let mut in_degree: BTreeMap<&str, usize> =
        resolved.iter().map(|m| (m.as_str(), 0usize)).collect();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for (module, deps) in requires_edges {
        for dep in deps {
            if resolved.contains(dep) {
                dependents
                    .entry(dep.as_str())
                    .or_default()
                    .push(module.as_str());
                if let Some(count) = in_degree.get_mut(module.as_str()) {
                    *count += 1;
                }
            }
        }
    }

    let mut ready: BTreeSet<&str> = in_degree
        .iter()
        .filter_map(|(&m, &deg)| (deg == 0).then_some(m))
        .collect();

    let mut order = Vec::with_capacity(resolved.len());
    while let Some(&next) = ready
        .contains("java.base")
        .then_some(&"java.base")
        .or_else(|| ready.first())
    {
        ready.remove(next);
        order.push(next.to_string());
        if let Some(children) = dependents.get(next) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    // Fallback: include any remaining nodes deterministically (should be empty for a DAG).
    for m in resolved {
        if !order.contains(m) {
            order.push(m.clone());
        }
    }

    order
}

fn check_split_packages(ordered: &[String], discovery: &ModuleDiscovery) -> Result<()> {
    let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
    for mod_name in ordered {
        let Some(src) = discovery.modules.get(mod_name) else {
            continue;
        };
        for pkg in &src.packages {
            if let Some(&existing) = owners.get(pkg.as_str())
                && existing != mod_name.as_str()
            {
                return Err(Error::SplitPackage {
                    package: pkg.clone(),
                    module_a: existing.to_string(),
                    module_b: mod_name.clone(),
                });
            }
            owners.insert(pkg.as_str(), mod_name.as_str());
        }
    }
    Ok(())
}

fn compute_service_bindings(
    ordered: &[String],
    discovery: &ModuleDiscovery,
) -> Vec<ServiceBinding> {
    let mut users_by_service: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for mod_name in ordered {
        if let Some(src) = discovery.modules.get(mod_name) {
            for svc in &src.description.uses {
                users_by_service
                    .entry(svc.as_str())
                    .or_default()
                    .insert(mod_name.clone());
            }
        }
    }

    let mut bindings = Vec::new();
    for mod_name in ordered {
        let Some(src) = discovery.modules.get(mod_name) else {
            continue;
        };
        for prov in &src.description.provides {
            if let Some(users) = users_by_service.get(prov.service.as_str()) {
                bindings.push(ServiceBinding {
                    provider_module: mod_name.clone(),
                    service: prov.service.clone(),
                    used_by: users.iter().cloned().collect(),
                });
            }
        }
    }

    bindings.sort_by(|a, b| {
        a.provider_module
            .cmp(&b.provider_module)
            .then_with(|| a.service.cmp(&b.service))
    });
    bindings
}

fn collect_resolution_warnings(ordered: &[String], discovery: &ModuleDiscovery) -> Vec<String> {
    let mut warnings = Vec::new();
    for mod_name in ordered {
        let Some(src) = discovery.modules.get(mod_name) else {
            continue;
        };
        if let Some(res) = src.description.resolution
            && let Some(reason) = res.warn_if_resolved()
        {
            let msg = match reason {
                WarnIfResolved::Deprecated => {
                    format!("WARNING: Using deprecated module: {mod_name}")
                }
                WarnIfResolved::DeprecatedForRemoval => {
                    format!("WARNING: Using deprecated module slated for removal: {mod_name}")
                }
                WarnIfResolved::Incubating => {
                    format!("WARNING: Using incubator module: {mod_name}")
                }
            };
            warnings.push(msg);
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_topological_order_diamond_and_fallback() {
        // Diamond DAG: top requires left & right; left & right require java.base.
        let resolved: BTreeSet<String> = ["java.base", "left", "right", "top"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert(
            "left".to_string(),
            BTreeSet::from(["java.base".to_string(), "ignored.external".to_string()]),
        );
        edges.insert(
            "right".to_string(),
            BTreeSet::from(["java.base".to_string()]),
        );
        edges.insert(
            "top".to_string(),
            BTreeSet::from(["left".to_string(), "right".to_string()]),
        );
        // Edge whose source is not in `resolved` exercises the missing `in_degree` branch.
        edges.insert(
            "orphan".to_string(),
            BTreeSet::from(["java.base".to_string()]),
        );

        let order = topological_order(&resolved, &edges);
        assert_eq!(order, vec!["java.base", "left", "right", "top"]);

        // Cyclic input exercises the fallback loop for remaining nodes.
        let cyclic_resolved: BTreeSet<String> =
            ["a", "b"].into_iter().map(str::to_string).collect();
        let mut cyclic_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        cyclic_edges.insert("a".to_string(), BTreeSet::from(["b".to_string()]));
        cyclic_edges.insert("b".to_string(), BTreeSet::from(["a".to_string()]));
        let cyclic_order = topological_order(&cyclic_resolved, &cyclic_edges);
        assert_eq!(cyclic_order, vec!["a", "b"]);
    }
}
