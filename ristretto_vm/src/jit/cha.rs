//! Class Hierarchy Analysis (CHA) registry with exact per-method dependency tracking for
//! Stage-4 devirtualization, CHA-speculative inlining, and zero-collateral invalidation.

use ahash::{AHashMap, AHashSet};
use parking_lot::RwLock;
use ristretto_classfile::ClassAccessFlags;
use ristretto_classloader::{Class, ResolvedMethod};
use std::sync::Arc;

/// Cache key for single/dominant CHA query results:
/// `(base_class_ptr, resolved_declaring_class_ptr, resolved_method_ptr, is_interface)`.
type ChaQueryKey = (usize, usize, usize, bool);

/// Result of a dominant CHA query: `(dominant_target, excluded_concrete_subclasses)`.
type DominantResult = (ResolvedMethod, Vec<Arc<Class>>);

/// Maximum cached entries per CHA query map before clearing on insert (bounded memory).
const MAX_CHA_QUERY_CACHE_ENTRIES: usize = 16_384;

/// Recorded method-precise CHA assumption tying a compiled method (and optional in-flight
/// compilation token) to a single concrete target for `resolved` under a base class or interface.
struct ChaDependency {
    /// Compiled method key (`cache_key(method)`) relying on this CHA assumption.
    dependent_method_key: usize,
    /// Non-zero unique token of the in-flight compilation that recorded this assumption (`0` for
    /// runtime `CallIc` devirtualization on an already-published compiled method).
    compile_id: u64,
    /// `Arc::as_ptr` of the assumed unique concrete target `Method`.
    target_method_ptr: usize,
    /// `Arc::as_ptr` of the declaring `Class` of the assumed unique concrete target `Method`.
    target_class_ptr: usize,
    /// Resolved symbolic method descriptor checked against newly linked concrete subclasses.
    resolved: ResolvedMethod,
    /// `true` for `invokeinterface` assumptions (requires the selected override to be `public`).
    is_interface: bool,
}

/// Per-VM linked class hierarchy protected by an `RwLock` for concurrent read-only queries,
/// unlocked method-selection walks, cached single/dominant CHA results, and method-precise
/// invalidation of ONLY the compiled methods whose assumed unique target is actually overridden
/// by a newly linked concrete class.
#[derive(Default)]
pub(super) struct ChaRegistry {
    /// Lazily flipped to `true` on the first CHA query so cold startup without JIT compilation
    /// never pays hash-table or string-clone overhead when linking classes.
    materialized: bool,
    /// Classes linked before the first CHA query; drained into the hierarchy maps on first query.
    pending: Vec<Arc<Class>>,
    /// Superclass `Arc::as_ptr` -> direct linked subclasses.
    subclasses: AHashMap<usize, Vec<Arc<Class>>>,
    /// Interface `Arc::as_ptr` -> direct linked implementing classes and sub-interfaces.
    interface_impls: AHashMap<usize, Vec<Arc<Class>>>,
    /// Internal JVM class name -> all linked `Class` definitions (supports multiple loaders).
    classes_by_name: AHashMap<String, Vec<Arc<Class>>>,
    /// Assumed base class/interface `Arc::as_ptr` -> method-precise CHA dependencies relying on a
    /// unique concrete implementation for a specific method under that base class/interface.
    dependents: AHashMap<usize, Vec<ChaDependency>>,
    /// O(1) deduplication set mirroring `dependents` keys
    /// `(base_ptr, dependent_method_key, compile_id, target_method_ptr, is_interface, decl_ptr, res_method_ptr)`.
    dep_keys: AHashSet<(usize, usize, u64, usize, bool, usize, usize)>,
    /// Monotonic counter allocating unique tokens for in-flight compilations (`0` reserved).
    next_compile_id: u64,
    /// Active in-flight compilation tokens -> `true` if any CHA assumption recorded for that
    /// compilation was invalidated before publication.
    active_compiles: AHashMap<u64, bool>,
    /// Monotonic version incremented whenever the linked class hierarchy mutates or assumptions
    /// are cleared; validates unlocked CHA computations before publishing dependencies/caches.
    hierarchy_version: u64,
    /// Cached `single_virtual_target` / `single_interface_target` results for `hierarchy_version`.
    single_cache: AHashMap<ChaQueryKey, Option<ResolvedMethod>>,
    /// Cached `dominant_virtual_target` / `dominant_interface_target` results for `hierarchy_version`.
    dominant_cache: AHashMap<ChaQueryKey, Option<DominantResult>>,
}

impl ChaRegistry {
    fn bump_hierarchy_version(&mut self) {
        self.hierarchy_version = self.hierarchy_version.wrapping_add(1);
        self.single_cache.clear();
        self.dominant_cache.clear();
    }

    /// Materializes deferred linked classes into the hierarchy maps on the first CHA query.
    fn materialize(&mut self) {
        if self.materialized {
            return;
        }
        self.materialized = true;
        let pending = std::mem::take(&mut self.pending);
        let mut changed = false;
        for class in &pending {
            if self.index_linked_class(class) {
                changed = true;
            }
        }
        if changed {
            self.bump_hierarchy_version();
        }
    }

    /// Inserts a non-primitive class into `classes_by_name`, and non-array classes into
    /// `subclasses` and `interface_impls`. Returns `true` if any hierarchy table changed.
    fn index_linked_class(&mut self, class: &Arc<Class>) -> bool {
        let mut hierarchy_changed = false;
        if let Some(by_name) = self.classes_by_name.get_mut(class.name()) {
            if !by_name.iter().any(|c| Arc::ptr_eq(c, class)) {
                by_name.push(class.clone());
                hierarchy_changed = true;
            }
        } else {
            self.classes_by_name
                .insert(class.name().to_owned(), vec![class.clone()]);
            hierarchy_changed = true;
        }
        if class.is_array() {
            return hierarchy_changed;
        }

        if let Ok(Some(parent)) = class.parent() {
            let entry = self
                .subclasses
                .entry(Arc::as_ptr(&parent) as usize)
                .or_default();
            if !entry.iter().any(|c| Arc::ptr_eq(c, class)) {
                entry.push(class.clone());
                hierarchy_changed = true;
            }
        }
        if class.has_interfaces_fast()
            && let Ok(ifaces) = class.interfaces()
        {
            for iface in ifaces {
                let entry = self
                    .interface_impls
                    .entry(Arc::as_ptr(&iface) as usize)
                    .or_default();
                if !entry.iter().any(|c| Arc::ptr_eq(c, class)) {
                    entry.push(class.clone());
                    hierarchy_changed = true;
                }
            }
        }
        hierarchy_changed
    }

    /// Registers a newly linked (or manually registered) class in the hierarchy tables and returns
    /// the exact set of compiled method keys (`cache_key(method)`) whose CHA assumptions were
    /// invalidated by `class`.
    pub(super) fn record_linked(&mut self, class: &Arc<Class>) -> Vec<usize> {
        if class.is_primitive() {
            return Vec::new();
        }
        if !self.materialized {
            self.pending.push(Arc::clone(class));
            return Vec::new();
        }
        if self.index_linked_class(class) {
            self.bump_hierarchy_version();
        }
        if class.is_array() {
            return Vec::new();
        }

        // Interfaces and abstract classes cannot be instantiated and cannot be supertypes of any
        // already-linked concrete class; any future concrete subclass/implementor will traverse
        // all transitive base classes/interfaces when it is linked.
        if self.dependents.is_empty()
            || class.is_interface()
            || class
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::ABSTRACT)
        {
            return Vec::new();
        }

        // Walk `class` and all transitive superclasses/interfaces, invalidating ONLY dependencies
        // whose concrete method selection on `class` diverges from the assumed unique target.
        let mut visited: AHashSet<usize> = AHashSet::default();
        let mut stack: Vec<Arc<Class>> = vec![class.clone()];
        let mut affected: AHashSet<usize> = AHashSet::default();
        while let Some(anc) = stack.pop() {
            let ptr = Arc::as_ptr(&anc) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            let remove_key = if let Some(deps) = self.dependents.get_mut(&ptr) {
                deps.retain(|dep| {
                    let still_valid =
                        class
                            .select_concrete_method(&dep.resolved)
                            .is_ok_and(|selected| {
                                Arc::as_ptr(&selected.method) as usize == dep.target_method_ptr
                                    && (!dep.is_interface || selected.method.is_public())
                            });
                    if still_valid {
                        true
                    } else {
                        self.dep_keys.remove(&(
                            ptr,
                            dep.dependent_method_key,
                            dep.compile_id,
                            dep.target_method_ptr,
                            dep.is_interface,
                            Arc::as_ptr(&dep.resolved.declaring_class) as usize,
                            Arc::as_ptr(&dep.resolved.method) as usize,
                        ));
                        if dep.compile_id != 0
                            && let Some(stale) = self.active_compiles.get_mut(&dep.compile_id)
                        {
                            *stale = true;
                        }
                        affected.insert(dep.dependent_method_key);
                        false
                    }
                });
                deps.is_empty()
            } else {
                false
            };
            if remove_key {
                self.dependents.remove(&ptr);
            }
            if let Ok(Some(parent)) = anc.parent() {
                stack.push(parent);
            }
            if let Ok(ifaces) = anc.interfaces() {
                stack.extend(ifaces);
            }
        }
        affected.into_iter().collect()
    }

    /// Allocates a unique token tracking CHA assumptions for one in-flight compilation attempt.
    pub(super) fn begin_compile(&mut self) -> u64 {
        self.next_compile_id = self.next_compile_id.wrapping_add(1).max(1);
        let id = self.next_compile_id;
        self.active_compiles.insert(id, false);
        id
    }

    /// Consumes `compile_id` and returns `true` if any CHA assumption recorded for this
    /// compilation was invalidated (or cleared) before publication.
    pub(super) fn finish_compile(&mut self, compile_id: u64) -> bool {
        self.active_compiles.remove(&compile_id).unwrap_or(true)
    }

    /// Releases an in-flight compilation token on early exit/error without publishing.
    pub(super) fn abort_compile(&mut self, compile_id: u64) {
        self.active_compiles.remove(&compile_id);
    }

    /// Clears all live CHA assumptions after `Compiler::invalidate_all()` resets compiled code and
    /// inline caches, and marks all active in-flight compilations stale so they cannot publish
    /// pre-invalidation assumptions. Preserves `subclasses`, `interface_impls`, and `classes_by_name`.
    pub(super) fn clear_assumptions(&mut self) {
        self.dependents.clear();
        self.dep_keys.clear();
        self.bump_hierarchy_version();
        for stale in self.active_compiles.values_mut() {
            *stale = true;
        }
    }

    /// Removes unloaded classes from CHA hierarchy maps and dependency sets so unloaded classes
    /// are not retained or aliased by subsequent allocations.
    pub(super) fn on_classes_unloaded(
        &mut self,
        unloaded_class_ptrs: &AHashSet<usize>,
        dropped_methods: &AHashSet<usize>,
    ) {
        self.bump_hierarchy_version();
        if !self.materialized {
            self.pending
                .retain(|c| !unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize)));
            return;
        }
        self.subclasses.retain(|ptr, subs| {
            if unloaded_class_ptrs.contains(ptr) {
                return false;
            }
            subs.retain(|c| !unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize)));
            !subs.is_empty()
        });
        self.interface_impls.retain(|ptr, impls| {
            if unloaded_class_ptrs.contains(ptr) {
                return false;
            }
            impls.retain(|c| !unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize)));
            !impls.is_empty()
        });
        self.classes_by_name.retain(|_, list| {
            list.retain(|c| !unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize)));
            !list.is_empty()
        });
        self.dependents.retain(|ptr, deps| {
            if unloaded_class_ptrs.contains(ptr) {
                for dep in deps.iter() {
                    self.dep_keys.remove(&(
                        *ptr,
                        dep.dependent_method_key,
                        dep.compile_id,
                        dep.target_method_ptr,
                        dep.is_interface,
                        Arc::as_ptr(&dep.resolved.declaring_class) as usize,
                        Arc::as_ptr(&dep.resolved.method) as usize,
                    ));
                }
                return false;
            }
            deps.retain(|dep| {
                let keep = !unloaded_class_ptrs
                    .contains(&(Arc::as_ptr(&dep.resolved.declaring_class) as usize))
                    && !unloaded_class_ptrs.contains(&dep.target_class_ptr)
                    && !dropped_methods.contains(&dep.dependent_method_key)
                    && !dropped_methods.contains(&dep.target_method_ptr);
                if !keep {
                    self.dep_keys.remove(&(
                        *ptr,
                        dep.dependent_method_key,
                        dep.compile_id,
                        dep.target_method_ptr,
                        dep.is_interface,
                        Arc::as_ptr(&dep.resolved.declaring_class) as usize,
                        Arc::as_ptr(&dep.resolved.method) as usize,
                    ));
                }
                keep
            });
            !deps.is_empty()
        });
    }

    /// Looks up a linked class by internal JVM name compatible with `caller_class`'s loader.
    pub(super) fn find_linked_class(
        &self,
        name: &str,
        matches_loader: impl Fn(&Class) -> bool,
    ) -> Option<Arc<Class>> {
        if !self.materialized {
            return self
                .pending
                .iter()
                .find(|c| c.name() == name && matches_loader(c))
                .cloned();
        }
        let list = self.classes_by_name.get(name)?;
        list.iter().find(|c| matches_loader(c)).cloned()
    }

    fn dep_key_for(
        base_ptr: usize,
        dependent_method_key: usize,
        compile_id: u64,
        target: &ResolvedMethod,
        resolved: &ResolvedMethod,
        is_interface: bool,
    ) -> (usize, usize, u64, usize, bool, usize, usize) {
        (
            base_ptr,
            dependent_method_key,
            compile_id,
            Arc::as_ptr(&target.method) as usize,
            is_interface,
            Arc::as_ptr(&resolved.declaring_class) as usize,
            Arc::as_ptr(&resolved.method) as usize,
        )
    }

    fn has_dependency(
        &self,
        base_ptr: usize,
        dependent_method_key: usize,
        compile_id: u64,
        target: &ResolvedMethod,
        resolved: &ResolvedMethod,
        is_interface: bool,
    ) -> bool {
        let dep_key = Self::dep_key_for(
            base_ptr,
            dependent_method_key,
            compile_id,
            target,
            resolved,
            is_interface,
        );
        self.dep_keys.contains(&dep_key)
    }

    fn record_dependency(
        &mut self,
        base_ptr: usize,
        dependent_method_key: usize,
        compile_id: u64,
        target: &ResolvedMethod,
        resolved: &ResolvedMethod,
        is_interface: bool,
    ) {
        let dep_key = Self::dep_key_for(
            base_ptr,
            dependent_method_key,
            compile_id,
            target,
            resolved,
            is_interface,
        );
        if self.dep_keys.insert(dep_key) {
            let deps = self.dependents.entry(base_ptr).or_default();
            deps.push(ChaDependency {
                dependent_method_key,
                compile_id,
                target_method_ptr: Arc::as_ptr(&target.method) as usize,
                target_class_ptr: Arc::as_ptr(&target.declaring_class) as usize,
                resolved: resolved.clone(),
                is_interface,
            });
        }
    }

    fn insert_single_cache(&mut self, key: ChaQueryKey, val: Option<ResolvedMethod>) {
        if self.single_cache.len() >= MAX_CHA_QUERY_CACHE_ENTRIES {
            self.single_cache.clear();
        }
        self.single_cache.insert(key, val);
    }

    fn insert_dominant_cache(&mut self, key: ChaQueryKey, val: Option<DominantResult>) {
        if self.dominant_cache.len() >= MAX_CHA_QUERY_CACHE_ENTRIES {
            self.dominant_cache.clear();
        }
        self.dominant_cache.insert(key, val);
    }

    /// Snapshots all concrete linked classes in the hierarchy rooted at `base` (for `invokevirtual`
    /// when `is_interface == false`, or `invokeinterface` when `is_interface == true`) using pure
    /// pointer/Vec traversal so expensive `select_concrete_method` walks run outside any CHA lock.
    fn collect_concrete_candidates(
        &self,
        base: &Arc<Class>,
        is_interface: bool,
    ) -> Vec<Arc<Class>> {
        let mut worklist = vec![base.clone()];
        let mut visited = AHashSet::default();
        let mut candidates = Vec::new();
        while let Some(cls) = worklist.pop() {
            let ptr = Arc::as_ptr(&cls) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            if is_interface && cls.is_interface() {
                if let Some(impls) = self.interface_impls.get(&ptr) {
                    worklist.extend(impls.iter().cloned());
                }
                continue;
            }
            if let Some(subs) = self.subclasses.get(&ptr) {
                worklist.extend(subs.iter().cloned());
            }
            let is_abstract = cls
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::ABSTRACT);
            if cls.is_interface() || is_abstract {
                continue;
            }
            candidates.push(cls);
        }
        candidates
    }

    #[cfg(test)]
    pub(super) fn single_virtual_target(
        &mut self,
        base: &Arc<Class>,
        resolved: &ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ResolvedMethod> {
        if !can_query_cha_target(base, resolved, dependent_method_key, false) {
            return None;
        }
        self.materialize();
        let candidates = self.collect_concrete_candidates(base, false);
        let target = evaluate_single_target(&candidates, resolved, false)?;
        self.record_dependency(
            Arc::as_ptr(base) as usize,
            dependent_method_key,
            compile_id,
            &target,
            resolved,
            false,
        );
        Some(target)
    }

    #[cfg(test)]
    pub(super) fn single_interface_target(
        &mut self,
        iface: &Arc<Class>,
        resolved: &ResolvedMethod,
        dependent_method_key: usize,
        compile_id: u64,
    ) -> Option<ResolvedMethod> {
        if !can_query_cha_target(iface, resolved, dependent_method_key, true) {
            return None;
        }
        self.materialize();
        let candidates = self.collect_concrete_candidates(iface, true);
        let target = evaluate_single_target(&candidates, resolved, true)?;
        self.record_dependency(
            Arc::as_ptr(iface) as usize,
            dependent_method_key,
            compile_id,
            &target,
            resolved,
            true,
        );
        Some(target)
    }
}

fn can_query_cha_target(
    base: &Arc<Class>,
    resolved: &ResolvedMethod,
    dependent_method_key: usize,
    is_interface: bool,
) -> bool {
    if dependent_method_key == 0 || !base.is_linked() || resolved.method.is_static() {
        return false;
    }
    if is_interface {
        base.is_interface()
    } else {
        !base.is_interface() && !base.is_array() && base.name() != "java/lang/Object"
    }
}

fn evaluate_single_target(
    candidates: &[Arc<Class>],
    resolved: &ResolvedMethod,
    is_interface: bool,
) -> Option<ResolvedMethod> {
    let mut unique_target: Option<ResolvedMethod> = None;
    for cls in candidates {
        let selected = cls.select_concrete_method(resolved).ok()?;
        if is_interface && !selected.method.is_public() {
            return None;
        }
        match &unique_target {
            None => unique_target = Some(selected),
            Some(prev) => {
                if !Arc::ptr_eq(&prev.declaring_class, &selected.declaring_class)
                    || !Arc::ptr_eq(&prev.method, &selected.method)
                {
                    return None;
                }
            }
        }
    }
    unique_target
}

fn evaluate_dominant_target(
    candidates: &[Arc<Class>],
    resolved: &ResolvedMethod,
    is_interface: bool,
) -> Option<DominantResult> {
    let mut groups: Vec<(ResolvedMethod, Vec<Arc<Class>>)> = Vec::new();
    let mut total_concrete = 0usize;
    let mut max_group_len = 0usize;

    for cls in candidates {
        let selected = cls.select_concrete_method(resolved).ok()?;
        if is_interface && !selected.method.is_public() {
            return None;
        }
        total_concrete += 1;
        let new_len = if let Some((_, list)) = groups.iter_mut().find(|(rm, _)| {
            Arc::ptr_eq(&rm.declaring_class, &selected.declaring_class)
                && Arc::ptr_eq(&rm.method, &selected.method)
        }) {
            list.push(cls.clone());
            list.len()
        } else {
            groups.push((selected, vec![cls.clone()]));
            1
        };
        if new_len > max_group_len {
            max_group_len = new_len;
        }
        // `total_concrete - max_group_len` is monotonically non-decreasing as additional concrete
        // classes are visited; once it exceeds 4, `excluded_len <= 4` can never be satisfied.
        if total_concrete - max_group_len > 4 {
            return None;
        }
    }

    if groups.len() < 2 {
        return None;
    }
    let (dom_idx, (dom_method, dom_list)) = groups
        .iter()
        .enumerate()
        .max_by_key(|(_, (_, list))| list.len())?;
    let dom_count = dom_list.len();
    let excluded_len: usize = groups
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != dom_idx)
        .map(|(_, (_, list))| list.len())
        .sum();
    if dom_count < 2 || excluded_len == 0 || excluded_len > 4 || dom_count <= excluded_len {
        return None;
    }
    let dominant = dom_method.clone();
    let mut excluded = Vec::with_capacity(excluded_len);
    for (i, (_, list)) in groups.into_iter().enumerate() {
        if i != dom_idx {
            excluded.extend(list);
        }
    }
    Some((dominant, excluded))
}

fn ensure_materialized(lock: &RwLock<ChaRegistry>) {
    if !lock.read().materialized {
        lock.write().materialize();
    }
}

/// Concurrent read-snapshot -> unlocked method-selection -> version-validated dependency query
/// for a unique concrete `invokevirtual` (`is_interface == false`) or public `invokeinterface`
/// (`is_interface == true`) implementation of `resolved` under `base`.
pub(super) fn query_single_target(
    lock: &RwLock<ChaRegistry>,
    base: &Arc<Class>,
    resolved: &ResolvedMethod,
    dependent_method_key: usize,
    compile_id: u64,
    is_interface: bool,
) -> Option<ResolvedMethod> {
    if !can_query_cha_target(base, resolved, dependent_method_key, is_interface) {
        return None;
    }
    ensure_materialized(lock);
    let base_ptr = Arc::as_ptr(base) as usize;
    let cache_key: ChaQueryKey = (
        base_ptr,
        Arc::as_ptr(&resolved.declaring_class) as usize,
        Arc::as_ptr(&resolved.method) as usize,
        is_interface,
    );

    loop {
        let (version, candidates) = {
            let cha = lock.read();
            let ver = cha.hierarchy_version;
            if let Some(cached) = cha.single_cache.get(&cache_key) {
                let target = cached.as_ref()?.clone();
                if cha.has_dependency(
                    base_ptr,
                    dependent_method_key,
                    compile_id,
                    &target,
                    resolved,
                    is_interface,
                ) {
                    return Some(target);
                }
                drop(cha);
                let mut cha = lock.write();
                if cha.hierarchy_version != ver {
                    continue;
                }
                cha.record_dependency(
                    base_ptr,
                    dependent_method_key,
                    compile_id,
                    &target,
                    resolved,
                    is_interface,
                );
                return Some(target);
            }
            (ver, cha.collect_concrete_candidates(base, is_interface))
        };

        let computed = evaluate_single_target(&candidates, resolved, is_interface);

        let mut cha = lock.write();
        if cha.hierarchy_version != version {
            continue;
        }
        cha.insert_single_cache(cache_key, computed.clone());
        let target = computed?;
        cha.record_dependency(
            base_ptr,
            dependent_method_key,
            compile_id,
            &target,
            resolved,
            is_interface,
        );
        return Some(target);
    }
}

/// Concurrent read-snapshot -> unlocked method-selection -> version-validated dependency query
/// for a dominant concrete `invokevirtual` (`is_interface == false`) or public `invokeinterface`
/// (`is_interface == true`) implementation of `resolved` under `base`.
pub(super) fn query_dominant_target(
    lock: &RwLock<ChaRegistry>,
    base: &Arc<Class>,
    resolved: &ResolvedMethod,
    dependent_method_key: usize,
    compile_id: u64,
    is_interface: bool,
    accept: impl Fn(&ResolvedMethod, usize) -> bool,
) -> Option<DominantResult> {
    if !can_query_cha_target(base, resolved, dependent_method_key, is_interface) {
        return None;
    }
    ensure_materialized(lock);
    let base_ptr = Arc::as_ptr(base) as usize;
    let cache_key: ChaQueryKey = (
        base_ptr,
        Arc::as_ptr(&resolved.declaring_class) as usize,
        Arc::as_ptr(&resolved.method) as usize,
        is_interface,
    );

    loop {
        let (version, candidates) = {
            let cha = lock.read();
            let ver = cha.hierarchy_version;
            if let Some(cached) = cha.dominant_cache.get(&cache_key) {
                let (dom, excl) = cached.as_ref()?;
                if !accept(dom, excl.len()) {
                    return None;
                }
                let result = (dom.clone(), excl.clone());
                if cha.has_dependency(
                    base_ptr,
                    dependent_method_key,
                    compile_id,
                    &result.0,
                    resolved,
                    is_interface,
                ) {
                    return Some(result);
                }
                drop(cha);
                let mut cha = lock.write();
                if cha.hierarchy_version != ver {
                    continue;
                }
                cha.record_dependency(
                    base_ptr,
                    dependent_method_key,
                    compile_id,
                    &result.0,
                    resolved,
                    is_interface,
                );
                return Some(result);
            }
            (ver, cha.collect_concrete_candidates(base, is_interface))
        };

        let computed = evaluate_dominant_target(&candidates, resolved, is_interface);

        let mut cha = lock.write();
        if cha.hierarchy_version != version {
            continue;
        }
        cha.insert_dominant_cache(cache_key, computed.clone());
        let (dominant, excluded) = computed?;
        if !accept(&dominant, excluded.len()) {
            return None;
        }
        cha.record_dependency(
            base_ptr,
            dependent_method_key,
            compile_id,
            &dominant,
            resolved,
            is_interface,
        );
        return Some((dominant, excluded));
    }
}

/// Lock-free O(1) lookup mapping an Immix GC `type_id` back to its concrete `Arc<Class>` via the
/// collector's `TypeTable`. Works for regular, JDK, hidden lambda, and synthetic classes alike.
#[must_use]
pub(crate) fn class_for_type_id(
    gc: &ristretto_gc::GarbageCollector,
    type_id: u32,
) -> Option<Arc<Class>> {
    if type_id == 0 {
        return None;
    }
    let desc = gc.types().get(type_id)?;
    let owner = desc.klass_owner.as_ref()?.clone();
    owner.downcast::<Class>().ok()
}

/// Fast synchronous assignability check verifying `sub` is `sup`, a subclass of `sup`, or
/// implements `sup` (directly or transitively).
#[must_use]
pub(crate) fn is_class_assignable_to(sub: &Arc<Class>, sup: &Arc<Class>) -> bool {
    if Arc::ptr_eq(sub, sup) {
        return true;
    }
    if sup.name() == "java/lang/Object" {
        return true;
    }
    if !sup.is_interface() {
        let mut cur = sub.parent().ok().flatten();
        while let Some(c) = cur {
            if Arc::ptr_eq(&c, sup) {
                return true;
            }
            cur = c.parent().ok().flatten();
        }
        return false;
    }
    let mut visited = AHashSet::default();
    let mut stack = vec![sub.clone()];
    while let Some(c) = stack.pop() {
        let ptr = Arc::as_ptr(&c) as usize;
        if !visited.insert(ptr) {
            continue;
        }
        if Arc::ptr_eq(&c, sup) {
            return true;
        }
        if let Ok(ifaces) = c.interfaces() {
            stack.extend(ifaces);
        }
        if let Ok(Some(parent)) = c.parent() {
            stack.push(parent);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassFile, ConstantPool, Method, MethodAccessFlags};

    fn make_class(
        name: &str,
        parent: Option<Arc<Class>>,
        interfaces: Vec<Arc<Class>>,
        flags: ClassAccessFlags,
        methods: &[(&str, &str)],
    ) -> ristretto_classloader::Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let super_class = if let Some(p) = &parent {
            pool.add_class(p.name())?
        } else {
            0
        };
        let mut iface_indices = Vec::with_capacity(interfaces.len());
        for iface in &interfaces {
            iface_indices.push(pool.add_class(iface.name())?);
        }
        let code_name = pool.add_utf8("Code")?;
        let mut cf_methods = Vec::with_capacity(methods.len());
        for &(mname, mdesc) in methods {
            let is_iface_abstract = flags.contains(ClassAccessFlags::INTERFACE)
                || flags.contains(ClassAccessFlags::ABSTRACT);
            let mflags = if is_iface_abstract {
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT
            } else {
                MethodAccessFlags::PUBLIC
            };
            let attrs = if is_iface_abstract {
                vec![]
            } else {
                vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Iconst_1, Instruction::Ireturn],
                    exception_table: vec![],
                    attributes: vec![],
                }]
            };
            cf_methods.push(Method {
                access_flags: mflags,
                name_index: pool.add_utf8(mname)?,
                descriptor_index: pool.add_utf8(mdesc)?,
                attributes: attrs,
            });
        }
        let class = Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_21,
                access_flags: flags,
                constant_pool: pool,
                this_class,
                super_class,
                interfaces: iface_indices,
                methods: cf_methods,
                ..Default::default()
            },
        )?;
        if let Some(p) = parent {
            class.set_parent(Some(p))?;
        }
        if !interfaces.is_empty() {
            class.set_interfaces(interfaces)?;
        }
        class.finalize_field_layout()?;
        Ok(class)
    }

    #[test]
    fn method_precise_invalidation_and_compile_id_isolation() -> crate::Result<()> {
        let mut cha = ChaRegistry::default();
        let object = make_class(
            "java/lang/Object",
            None,
            vec![],
            ClassAccessFlags::PUBLIC,
            &[],
        )?;
        let base = make_class(
            "test/PoolEntry",
            Some(object.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[("width", "()I"), ("tag", "()I")],
        )?;
        let unrelated_sub = make_class(
            "test/Utf8Entry",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[("tag", "()I")],
        )?;
        let abstract_sub = make_class(
            "test/AbstractWideEntry",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT,
            &[("width", "()I")],
        )?;
        let overriding_sub = make_class(
            "test/LongEntry",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[("width", "()I")],
        )?;

        assert_eq!(cha.record_linked(&object), Vec::<usize>::new());
        assert_eq!(cha.record_linked(&base), Vec::<usize>::new());

        let width_resolved = base.resolve_method("width", "()I")?;
        let dep_method_key = 0x1234usize;

        // Tier-2 starts compiling with `compile_id_t2` and records a CHA assumption on `width()`.
        let compile_id_t2 = cha.begin_compile();
        let unique = cha
            .single_virtual_target(&base, &width_resolved, dep_method_key, compile_id_t2)
            .expect("single concrete width() implementation");
        assert!(Arc::ptr_eq(&unique.declaring_class, &base));

        // Duplicate registration is deduplicated.
        assert!(
            cha.single_virtual_target(&base, &width_resolved, dep_method_key, compile_id_t2)
                .is_some()
        );

        // Linking an unrelated subclass (overrides only `tag()`, inherits `width()`) or an
        // abstract subclass MUST NOT invalidate the `width()` CHA assumption.
        assert_eq!(cha.record_linked(&unrelated_sub), Vec::<usize>::new());
        assert_eq!(cha.record_linked(&abstract_sub), Vec::<usize>::new());

        // Linking `LongEntry` (concrete override of `width()`) invalidates `dep_method_key` AND
        // marks `compile_id_t2` stale.
        let affected = cha.record_linked(&overriding_sub);
        assert_eq!(affected, vec![dep_method_key]);

        // A concurrent Tier-1 compilation starts AFTER `LongEntry` linked (`compile_id_t1`);
        // starting `compile_id_t1` MUST NOT clear `compile_id_t2`'s stale status!
        let compile_id_t1 = cha.begin_compile();
        assert!(
            cha.single_virtual_target(&base, &width_resolved, dep_method_key, compile_id_t1)
                .is_none()
        );
        assert!(cha.finish_compile(compile_id_t2));
        assert!(!cha.finish_compile(compile_id_t1));

        // Verify `clear_assumptions` marks active compilations stale and `abort_compile` cleans up.
        let active_id = cha.begin_compile();
        let aborted_id = cha.begin_compile();
        cha.abort_compile(aborted_id);
        cha.clear_assumptions();
        assert!(cha.finish_compile(active_id));

        // Verify `on_classes_unloaded` drops dependencies referencing unloaded classes.
        let unload_id = cha.begin_compile();
        let tag_iface = make_class(
            "test/Taggable",
            Some(object.clone()),
            vec![],
            ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT,
            &[("id", "()I")],
        )?;
        let tag_impl = make_class(
            "test/TagImpl",
            Some(object),
            vec![tag_iface.clone()],
            ClassAccessFlags::PUBLIC,
            &[("id", "()I")],
        )?;
        assert_eq!(cha.record_linked(&tag_iface), Vec::<usize>::new());
        assert_eq!(cha.record_linked(&tag_impl), Vec::<usize>::new());
        let id_resolved = tag_iface.resolve_interface_method("id", "()I")?;
        assert!(
            cha.single_interface_target(&tag_iface, &id_resolved, dep_method_key, unload_id)
                .is_some()
        );
        let unloaded = AHashSet::from([Arc::as_ptr(&tag_impl) as usize]);
        cha.on_classes_unloaded(&unloaded, &AHashSet::new());
        assert!(!cha.finish_compile(unload_id));
        Ok(())
    }

    #[test]
    fn concurrent_cha_caches_dominant_queries_and_invalidates_on_link() -> crate::Result<()> {
        let cha = RwLock::new(ChaRegistry::default());
        let object = make_class(
            "java/lang/Object",
            None,
            vec![],
            ClassAccessFlags::PUBLIC,
            &[],
        )?;
        let base = make_class(
            "test/BaseOp",
            Some(object.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[("eval", "()I")],
        )?;
        let inh1 = make_class(
            "test/Inh1",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[],
        )?;
        let inh2 = make_class(
            "test/Inh2",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[],
        )?;
        let ov1 = make_class(
            "test/Ov1",
            Some(base.clone()),
            vec![],
            ClassAccessFlags::PUBLIC,
            &[("eval", "()I")],
        )?;
        {
            let mut reg = cha.write();
            for c in [&object, &base, &inh1, &inh2, &ov1] {
                reg.record_linked(c);
            }
        }
        let eval_resolved = base.resolve_method("eval", "()I")?;
        let cid = cha.write().begin_compile();
        // 3 classes inherit `BaseOp.eval`, 1 (`Ov1`) overrides -> dominant target = `BaseOp.eval`.
        let (dom, excl) =
            query_dominant_target(&cha, &base, &eval_resolved, 0x99, cid, false, |_, _| true)
                .expect("dominant target should be found");
        assert!(Arc::ptr_eq(&dom.declaring_class, &base));
        assert_eq!(excl.len(), 1);
        assert!(excl.first().is_some_and(|c| Arc::ptr_eq(c, &ov1)));
        assert_eq!(cha.read().dominant_cache.len(), 1);

        // Second query hits cache and reuses existing dependency without write lock.
        let (dom2, excl2) =
            query_dominant_target(&cha, &base, &eval_resolved, 0x99, cid, false, |_, _| true)
                .expect("cached dominant target");
        assert!(Arc::ptr_eq(&dom2.declaring_class, &base));
        assert_eq!(excl2.len(), 1);

        // Linking 4 more overriding subclasses pushes `excluded_len` to 5 (> 4): cache clears,
        // dependency invalidates, and dominant query returns `None` via early exit.
        for i in 2..=5 {
            let ov = make_class(
                &format!("test/Ov{i}"),
                Some(base.clone()),
                vec![],
                ClassAccessFlags::PUBLIC,
                &[("eval", "()I")],
            )?;
            cha.write().record_linked(&ov);
        }
        assert!(cha.write().finish_compile(cid));
        let cid2 = cha.write().begin_compile();
        assert!(
            query_dominant_target(&cha, &base, &eval_resolved, 0x99, cid2, false, |_, _| true)
                .is_none()
        );
        assert!(!cha.write().finish_compile(cid2));
        Ok(())
    }
}
