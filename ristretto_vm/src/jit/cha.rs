//! Class Hierarchy Analysis (CHA) registry with exact per-method dependency tracking for
//! Stage-4 devirtualization, CHA-speculative inlining, and zero-collateral invalidation.

use crate::VM;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::ClassAccessFlags;
use ristretto_classloader::{Class, ResolvedMethod};
use std::sync::Arc;

/// Per-VM linked class hierarchy tracked under a single mutex for strictly ordered CHA queries
/// and targeted invalidation of ONLY the compiled methods depending on an invalidated ancestor.
#[derive(Default)]
pub(super) struct ChaRegistry {
    /// Superclass `Arc::as_ptr` -> direct linked subclasses.
    subclasses: AHashMap<usize, Vec<Arc<Class>>>,
    /// Interface `Arc::as_ptr` -> direct linked implementing classes and sub-interfaces.
    interface_impls: AHashMap<usize, Vec<Arc<Class>>>,
    /// Internal JVM class name -> all linked `Class` definitions (supports multiple loaders).
    classes_by_name: AHashMap<String, Vec<Arc<Class>>>,
    /// Assumed superclass/interface `Arc::as_ptr` -> compiled method keys (`cache_key(method)`)
    /// relying on a unique CHA implementation for that class/interface.
    dependents: AHashMap<usize, AHashSet<usize>>,
    /// Method keys whose in-flight compilation had a CHA assumption invalidated before publication.
    stale_compiles: AHashSet<usize>,
}

impl ChaRegistry {
    /// Registers a newly linked (or manually registered) class in the hierarchy tables and returns
    /// the exact set of compiled method keys (`cache_key(method)`) whose CHA assumptions were
    /// invalidated by `class`.
    pub(super) fn record_linked(&mut self, class: &Arc<Class>) -> Vec<usize> {
        if class.is_array() || class.is_primitive() {
            return Vec::new();
        }
        let by_name = self
            .classes_by_name
            .entry(class.name().to_owned())
            .or_default();
        if !by_name.iter().any(|c| Arc::ptr_eq(c, class)) {
            by_name.push(class.clone());
        }

        if let Ok(Some(parent)) = class.parent() {
            let entry = self
                .subclasses
                .entry(Arc::as_ptr(&parent) as usize)
                .or_default();
            if !entry.iter().any(|c| Arc::ptr_eq(c, class)) {
                entry.push(class.clone());
            }
        }
        if let Ok(ifaces) = class.interfaces() {
            for iface in ifaces {
                let entry = self
                    .interface_impls
                    .entry(Arc::as_ptr(&iface) as usize)
                    .or_default();
                if !entry.iter().any(|c| Arc::ptr_eq(c, class)) {
                    entry.push(class.clone());
                }
            }
        }

        if self.dependents.is_empty() {
            return Vec::new();
        }

        // Walk all transitive superclasses and interfaces of `class` and collect ONLY the
        // compiled methods that depended on those invalidated ancestors.
        let mut visited: AHashSet<usize> = AHashSet::default();
        let mut stack: Vec<Arc<Class>> = Vec::new();
        if let Ok(Some(parent)) = class.parent() {
            stack.push(parent);
        }
        if let Ok(ifaces) = class.interfaces() {
            stack.extend(ifaces);
        }
        let mut affected: AHashSet<usize> = AHashSet::default();
        while let Some(anc) = stack.pop() {
            let ptr = Arc::as_ptr(&anc) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            if let Some(deps) = self.dependents.remove(&ptr) {
                for key in deps {
                    self.stale_compiles.insert(key);
                    affected.insert(key);
                }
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

    /// Clears any stale-compile marker before starting a fresh compilation of `method_key`.
    pub(super) fn begin_compile(&mut self, method_key: usize) {
        self.stale_compiles.remove(&method_key);
    }

    /// Returns `true` (and clears the marker) if a CHA assumption used by `method_key` was
    /// invalidated while `method_key` was compiling.
    pub(super) fn take_stale_compile(&mut self, method_key: usize) -> bool {
        self.stale_compiles.remove(&method_key)
    }

    /// Clears all live CHA assumptions after `Compiler::invalidate_all()` resets compiled code and
    /// inline caches. Preserves `subclasses`, `interface_impls`, and `classes_by_name`.
    pub(super) fn clear_assumptions(&mut self) {
        self.dependents.clear();
        self.stale_compiles.clear();
    }

    /// Removes unloaded classes from CHA hierarchy maps and dependency sets so unloaded classes
    /// are not retained or aliased by subsequent allocations.
    pub(super) fn on_classes_unloaded(&mut self, unloaded_class_ptrs: &AHashSet<usize>) {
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
        self.dependents
            .retain(|ptr, _| !unloaded_class_ptrs.contains(ptr));
    }

    /// Looks up a linked class by internal JVM name compatible with `caller_class`'s loader.
    pub(super) fn find_linked_class(
        &self,
        name: &str,
        matches_loader: impl Fn(&Class) -> bool,
    ) -> Option<Arc<Class>> {
        let list = self.classes_by_name.get(name)?;
        list.iter().find(|c| matches_loader(c)).cloned()
    }

    /// Queries CHA for a unique concrete `invokevirtual` implementation of `resolved` across
    /// `base` and all currently linked subclasses. Records `dependent_method_key` on all visited
    /// hierarchy nodes before returning `Some` so any future subclass invalidates `dependent_method_key`.
    pub(super) fn single_virtual_target(
        &mut self,
        base: &Arc<Class>,
        resolved: &ResolvedMethod,
        dependent_method_key: usize,
    ) -> Option<ResolvedMethod> {
        if dependent_method_key == 0
            || !base.is_linked()
            || base.is_interface()
            || base.is_array()
            || base.name() == "java/lang/Object"
            || resolved.method.is_static()
        {
            return None;
        }
        let mut worklist = vec![base.clone()];
        let mut visited = AHashSet::default();
        let mut unique_target: Option<ResolvedMethod> = None;

        while let Some(cls) = worklist.pop() {
            let ptr = Arc::as_ptr(&cls) as usize;
            if !visited.insert(ptr) {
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
            let selected = cls.select_concrete_method(resolved).ok()?;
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

        let target = unique_target?;
        for ptr in visited {
            self.dependents
                .entry(ptr)
                .or_default()
                .insert(dependent_method_key);
        }
        Some(target)
    }

    /// Queries CHA for a unique concrete public `invokeinterface` implementation of `resolved`
    /// across all currently linked classes implementing `iface` (directly or via sub-interfaces).
    /// Records `dependent_method_key` on all visited interfaces and classes before returning `Some`.
    pub(super) fn single_interface_target(
        &mut self,
        iface: &Arc<Class>,
        resolved: &ResolvedMethod,
        dependent_method_key: usize,
    ) -> Option<ResolvedMethod> {
        if dependent_method_key == 0
            || !iface.is_linked()
            || !iface.is_interface()
            || resolved.method.is_static()
        {
            return None;
        }
        let mut worklist = vec![iface.clone()];
        let mut visited = AHashSet::default();
        let mut unique_target: Option<ResolvedMethod> = None;

        while let Some(cls) = worklist.pop() {
            let ptr = Arc::as_ptr(&cls) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            if cls.is_interface() {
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
            if is_abstract {
                continue;
            }
            let selected = cls.select_concrete_method(resolved).ok()?;
            if !selected.method.is_public() {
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

        let target = unique_target?;
        for ptr in visited {
            self.dependents
                .entry(ptr)
                .or_default()
                .insert(dependent_method_key);
        }
        Some(target)
    }
}

/// Lock-free O(1) lookup mapping an Immix GC `type_id` back to its concrete `Arc<Class>` via the
/// collector's `TypeTable`. Works for regular, JDK, hidden lambda, and synthetic classes alike.
#[must_use]
pub(super) fn class_for_type_id(vm: &VM, type_id: u32) -> Option<Arc<Class>> {
    if type_id == 0 {
        return None;
    }
    let desc = vm.garbage_collector().types().get(type_id)?;
    let owner = desc.klass_owner.as_ref()?.clone();
    owner.downcast::<Class>().ok()
}

/// Fast synchronous assignability check verifying `sub` is `sup`, a subclass of `sup`, or
/// implements `sup` (directly or transitively).
#[must_use]
pub(super) fn is_class_assignable_to(sub: &Arc<Class>, sup: &Arc<Class>) -> bool {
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
