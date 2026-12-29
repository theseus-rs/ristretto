//! Method lookup and receiver selection over linked class hierarchies.

use crate::{Class, Method, Value};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, FieldType, JAVA_25,
    MethodAccessFlags,
};
use std::collections::HashSet;
use std::sync::Arc;

/// A method together with the class whose constant pool must be used to execute it.
#[derive(Clone, Debug)]
pub struct ResolvedMethod {
    /// The class that declares the method.
    pub declaring_class: Arc<Class>,
    /// The resolved or selected method.
    pub method: Arc<Method>,
}

/// Failures during method lookup or receiver selection.
///
/// The runtime translates these into Java linkage errors without requiring the classloader
/// to depend on the VM's error types.
#[derive(Debug, thiserror::Error)]
pub enum MethodResolutionError {
    /// The requested method does not exist.
    #[error("{0}")]
    NoSuchMethod(String),
    /// An instance call targets a static method, or interface defaults conflict.
    #[error("{0}")]
    IncompatibleClassChange(String),
    /// No concrete implementation exists for the receiver.
    #[error("{0}")]
    AbstractMethod(String),
    /// Class metadata could not be read.
    #[error(transparent)]
    ClassLoaderError(#[from] crate::Error),
}

impl Class {
    /// Select the launch entry point for the given Java runtime version.
    /// Java 25 and later prefer a non-private `main(String[])` over `main()`, including
    /// inherited methods. Earlier runtimes require the classic public static entry point.
    ///
    /// # Errors
    /// Returns an error if hierarchy metadata is unavailable or interface defaults conflict.
    pub fn resolve_main_method(
        self: &Arc<Self>,
        java_major_version: u16,
    ) -> Result<Option<ResolvedMethod>, MethodResolutionError> {
        if java_major_version < JAVA_25.java() {
            return Ok(self
                .main_method_candidate("([Ljava/lang/String;)V")?
                .filter(|target| target.method.is_public() && target.method.is_static()));
        }

        for descriptor in ["([Ljava/lang/String;)V", "()V"] {
            if let Some(target) = self.main_method_candidate(descriptor)? {
                return Ok(Some(target));
            }
        }

        Ok(None)
    }

    /// Find a declared or inherited candidate without treating private superclass methods
    /// or static interface methods as inherited members of the launch class.
    fn main_method_candidate(
        self: &Arc<Self>,
        descriptor: &str,
    ) -> Result<Option<ResolvedMethod>, MethodResolutionError> {
        let mut current = Some(self.clone());
        let mut same_package = true;
        while let Some(class) = current {
            // Package access is lost if any intermediate superclass is in another package.
            same_package = same_package && self.same_runtime_package(&class)?;
            if let Some(method) = class.method("main", descriptor)
                && !method.is_private()
                && (same_package
                    || method.is_public()
                    || method.access_flags().contains(MethodAccessFlags::PROTECTED))
            {
                return Ok(Some(ResolvedMethod {
                    declaring_class: class,
                    method,
                }));
            }
            current = class.parent()?;
        }
        interface_method(self, "main", descriptor)
    }

    /// Resolve a method in this linked class hierarchy, preserving its declaring class.
    /// Unlike [`Class::method`], this searches ancestors and interface defaults.
    /// Constructors and class initializers are never inherited.
    ///
    /// # Errors
    /// Returns an error when no method exists or metadata is unavailable. Interface
    /// default conflicts are deferred to selection, just as for interface references.
    pub fn resolve_method(
        self: &Arc<Self>,
        name: &str,
        descriptor: &str,
    ) -> Result<ResolvedMethod, MethodResolutionError> {
        if self.is_interface() {
            return self.resolve_interface_method(name, descriptor);
        }
        let mut current = Some(self.clone());
        while let Some(candidate) = current {
            if let Some(method) = candidate.method(name, descriptor) {
                return Ok(ResolvedMethod {
                    declaring_class: candidate,
                    method,
                });
            }
            if name == CONSTRUCTOR_NAME || name == CLASS_INITIALIZER_NAME {
                break;
            }
            current = candidate.parent()?;
        }
        if name != CONSTRUCTOR_NAME
            && name != CLASS_INITIALIZER_NAME
            && let Some(target) = interface_resolution_candidate(self, name, descriptor)?
        {
            return Ok(target);
        }
        Err(MethodResolutionError::NoSuchMethod(
            [
                "Method ",
                name,
                descriptor,
                " not found in class ",
                self.name(),
            ]
            .concat(),
        ))
    }

    /// Resolve an interface method, including Object methods and maximally specific
    /// superinterfaces in the linked hierarchy. Conflicting defaults are deferred to
    /// receiver selection, where class implementations take precedence.
    ///
    /// # Errors
    /// Returns an error when no method exists or metadata is unavailable.
    pub fn resolve_interface_method(
        self: &Arc<Self>,
        name: &str,
        descriptor: &str,
    ) -> Result<ResolvedMethod, MethodResolutionError> {
        if let Some(method) = self.method(name, descriptor) {
            return Ok(ResolvedMethod {
                declaring_class: self.clone(),
                method,
            });
        }
        if let Some(object) = self.parent()?
            && let Some(method) = object.method(name, descriptor)
            && method.is_public()
            && !method.is_static()
        {
            return Ok(ResolvedMethod {
                declaring_class: object,
                method,
            });
        }
        if let Some(target) = interface_resolution_candidate(self, name, descriptor)? {
            return Ok(target);
        }
        Err(MethodResolutionError::NoSuchMethod(
            [
                "Method ",
                name,
                descriptor,
                " not found in interface ",
                self.name(),
            ]
            .concat(),
        ))
    }

    /// Select a resolved instance method for this receiver class in its linked hierarchy.
    /// Private methods remain bound to their declaring class; static methods are not overrides.
    /// Abstract targets are returned so callers can check access before rejecting them.
    /// Callers without those checks can use [`Class::select_concrete_method`].
    ///
    /// # Errors
    /// Returns an error for static, missing, or conflicting targets, or unavailable metadata.
    pub fn select_method(
        self: &Arc<Self>,
        resolved: &ResolvedMethod,
    ) -> Result<ResolvedMethod, MethodResolutionError> {
        if resolved.method.is_static() {
            return Err(MethodResolutionError::IncompatibleClassChange(
                [
                    "Method ",
                    resolved.declaring_class.name(),
                    ".",
                    resolved.method.name(),
                    " is static",
                ]
                .concat(),
            ));
        }
        if resolved.method.is_private() {
            return Ok(resolved.clone());
        }
        if !self.is_interface()
            && self.redefinition_version() == 0
            && Arc::ptr_eq(self, &resolved.declaring_class)
        {
            return Ok(resolved.clone());
        }
        let name = resolved.method.name();
        let descriptor = resolved.method.descriptor();
        // Public and protected declarations are overridable by every subclass in the hierarchy,
        // so the most-derived matching non-static, non-private class method wins without building
        // an ancestor hierarchy or tracking transitive package-private overrides.
        if resolved.method.is_public()
            || resolved
                .method
                .access_flags()
                .contains(MethodAccessFlags::PROTECTED)
        {
            let mut current = Some(self.clone());
            while let Some(class) = current {
                if let Some(method) = class.method(name, descriptor)
                    && !method.is_static()
                    && !method.is_private()
                {
                    if !Arc::ptr_eq(&resolved.declaring_class, &class) {
                        resolved
                            .declaring_class
                            .constrain_method_signature(&class, &method)?;
                    }
                    return Ok(ResolvedMethod {
                        declaring_class: class,
                        method,
                    });
                }
                current = class.parent()?;
            }
            if let Some(target) = interface_method(self, name, descriptor)? {
                resolved
                    .declaring_class
                    .constrain_method_signature(&target.declaring_class, &target.method)?;
                return Ok(target);
            }
            return Err(MethodResolutionError::AbstractMethod(
                [
                    "Method ",
                    name,
                    descriptor,
                    " has no implementation in ",
                    self.name(),
                ]
                .concat(),
            ));
        }
        select_package_private_method(self, resolved, name, descriptor)
    }

    /// Select a concrete instance method for a caller with no further access checks.
    ///
    /// # Errors
    /// Returns an error for static, abstract, missing, or conflicting targets, or unavailable
    /// metadata.
    pub fn select_concrete_method(
        self: &Arc<Self>,
        resolved: &ResolvedMethod,
    ) -> Result<ResolvedMethod, MethodResolutionError> {
        concrete_method(self.select_method(resolved)?)
    }

    /// Select an `invokespecial` target from the symbolic class or interface.
    /// Superclass calls start at the caller's direct superclass under `ACC_SUPER`;
    /// receiver overrides never participate in this selection.
    ///
    /// # Errors
    /// Returns an error for static, abstract, missing, or conflicting targets, or
    /// unavailable metadata. The caller must check for a null receiver first.
    pub fn select_special_method(
        self: &Arc<Self>,
        caller: &Arc<Self>,
        resolved: &ResolvedMethod,
    ) -> Result<ResolvedMethod, MethodResolutionError> {
        let name = resolved.method.name();
        let descriptor = resolved.method.descriptor();
        if resolved.method.is_static() {
            return Err(MethodResolutionError::IncompatibleClassChange(
                [
                    "Method ",
                    resolved.declaring_class.name(),
                    ".",
                    name,
                    " is static",
                ]
                .concat(),
            ));
        }
        if name == CONSTRUCTOR_NAME {
            return concrete_method(resolved.clone());
        }
        let mut lookup = self.clone();
        // Java 8+ treats ACC_SUPER as set for every class, including older files.
        if !self.is_interface()
            && let Some(parent) = caller.parent()?
        {
            let mut current = Some(parent.clone());
            while let Some(ancestor) = current {
                if Arc::ptr_eq(&ancestor, self) {
                    lookup = parent;
                    break;
                }
                current = ancestor.parent()?;
            }
        }
        let mut current = Some(lookup.clone());
        while let Some(class) = current {
            if let Some(method) = class.method(name, descriptor)
                && !method.is_static()
                && (!lookup.is_interface() || Arc::ptr_eq(&class, &lookup) || method.is_public())
            {
                return concrete_method(ResolvedMethod {
                    declaring_class: class,
                    method,
                });
            }
            current = class.parent()?;
        }
        if let Some(target) = interface_method(&lookup, name, descriptor)? {
            return concrete_method(target);
        }
        Err(MethodResolutionError::AbstractMethod(
            [
                "Method ",
                name,
                descriptor,
                " has no implementation in ",
                lookup.name(),
            ]
            .concat(),
        ))
    }

    /// Determine whether two classes have the same package name and defining loader.
    /// Java class mirror identities take precedence over Rust loader identities because
    /// user-defined Java loaders can share the same Rust loader.
    ///
    /// # Errors
    /// Returns an error if class metadata or a class mirror's loader cannot be read.
    pub fn same_runtime_package(&self, other: &Self) -> crate::Result<bool> {
        if package_name(self.name()) != package_name(other.name()) {
            return Ok(false);
        }
        if let (Some(left), Some(right)) = (self.object()?, other.object()?) {
            let left = left.as_object_ref()?.value("classLoader")?;
            let right = right.as_object_ref()?.value("classLoader")?;
            return Ok(match (&left, &right) {
                (Value::Object(None), Value::Object(None)) => true,
                (Value::Object(Some(left)), Value::Object(Some(right))) => left.ptr_eq(right),
                _ => false,
            });
        }
        Ok(match (self.class_loader()?, other.class_loader()?) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(&left, &right),
            _ => false,
        })
    }

    /// Validate superclass, superinterface, and final-method overriding constraints
    /// per JVMS §5.3.5 and §5.4.5.
    ///
    /// # Errors
    /// Returns [`MethodResolutionError::IncompatibleClassChange`] when a class extends a
    /// `final` class or an interface, implements a non-interface, or overrides a `final`
    /// superclass instance method.
    pub fn validate_hierarchy(self: &Arc<Self>) -> Result<(), MethodResolutionError> {
        if self.is_array() || self.is_primitive() {
            return Ok(());
        }
        if let Some(parent) = self.parent()? {
            if self.is_interface() {
                if parent.name() != "java/lang/Object" {
                    return Err(MethodResolutionError::IncompatibleClassChange(
                        [
                            "interface ",
                            self.name(),
                            " must have java/lang/Object as superclass, found ",
                            parent.name(),
                        ]
                        .concat(),
                    ));
                }
            } else {
                if parent.is_interface() {
                    return Err(MethodResolutionError::IncompatibleClassChange(
                        [
                            "class ",
                            self.name(),
                            " cannot extend interface ",
                            parent.name(),
                        ]
                        .concat(),
                    ));
                }
                if parent
                    .class_file()
                    .access_flags
                    .contains(ClassAccessFlags::FINAL)
                {
                    return Err(MethodResolutionError::IncompatibleClassChange(
                        [
                            "class ",
                            self.name(),
                            " cannot inherit from final class ",
                            parent.name(),
                        ]
                        .concat(),
                    ));
                }
                validate_sealed_supertype(self, &parent)?;
            }
        }
        for interface in self.interfaces()? {
            if !interface.is_interface() {
                return Err(MethodResolutionError::IncompatibleClassChange(
                    [
                        "class ",
                        self.name(),
                        " cannot implement non-interface ",
                        interface.name(),
                    ]
                    .concat(),
                ));
            }
            validate_sealed_supertype(self, &interface)?;
        }
        if !self.is_interface() {
            validate_final_method_overrides(self)?;
        }
        Ok(())
    }

    /// Impose a JVMS §5.3.4 / §5.4.3.2 loading constraint on a field's reference element type
    /// between `self`'s defining loader and `other`'s defining loader.
    ///
    /// # Errors
    /// Returns [`crate::Error::LoadingConstraint`] if the two defining class loaders disagree
    /// on the definition of the referenced class or interface type.
    pub fn constrain_field_type(&self, other: &Self, field_type: &FieldType) -> crate::Result<()> {
        let (Some(source), Some(target)) = (self.class_loader()?, other.class_loader()?) else {
            return Ok(());
        };
        if Arc::ptr_eq(&source, &target) {
            return Ok(());
        }
        let mut component = field_type;
        while let FieldType::Array(inner) = component {
            component = inner;
        }
        if let FieldType::Object(name) = component {
            source.constrain(&target, name)?;
        }
        Ok(())
    }

    /// Impose JVMS §5.3.4 loading constraints on every reference parameter and return element type
    /// of `method` between `self`'s defining loader and `other`'s defining loader.
    ///
    /// # Errors
    /// Returns [`crate::Error::LoadingConstraint`] if the two defining class loaders disagree
    /// on the definition of any referenced class or interface type in the descriptor.
    pub fn constrain_method_signature(&self, other: &Self, method: &Method) -> crate::Result<()> {
        let (Some(source), Some(target)) = (self.class_loader()?, other.class_loader()?) else {
            return Ok(());
        };
        if Arc::ptr_eq(&source, &target) {
            return Ok(());
        }
        for ty in method.parameters().iter().chain(method.return_type()) {
            let mut component = ty;
            while let FieldType::Array(inner) = component {
                component = inner;
            }
            if let FieldType::Object(name) = component {
                source.constrain(&target, name)?;
            }
        }
        Ok(())
    }

    /// Impose JVMS §5.4.2 / §5.3.4 loading constraints for methods declared in this class or
    /// interface that override superclass or superinterface methods across distinct defining
    /// loaders, and for inherited superclass or default implementations of superinterface methods.
    ///
    /// # Errors
    /// Returns [`MethodResolutionError::ClassLoaderError`] wrapping
    /// [`crate::Error::LoadingConstraint`] if any parameter or return type in an overridden or
    /// implemented method resolves to distinct definitions across the involved defining loaders.
    #[expect(
        clippy::too_many_lines,
        reason = "enforces both JVMS §5.4.2 overriding and inherited interface loading constraints"
    )]
    pub fn enforce_overriding_loading_constraints(
        self: &Arc<Self>,
    ) -> Result<(), MethodResolutionError> {
        if self.is_array() || self.is_primitive() {
            return Ok(());
        }
        let Some(self_loader) = self.class_loader()? else {
            return Ok(());
        };

        // O(direct supertypes) fast path: if every direct parent and interface already shares
        // `self_loader` and has a verified homogeneous loader hierarchy, no foreign defining
        // loader can exist anywhere in the transitive supertype graph.
        if direct_supertypes_homogeneous_loader(self, &self_loader)? {
            self.mark_homogeneous_loader_hierarchy();
            return Ok(());
        }

        let mut superclasses = Vec::new();
        let mut any_interfaces = self.has_interfaces_fast();
        let mut current = self.parent()?;
        while let Some(ancestor) = current {
            if !any_interfaces && ancestor.has_interfaces_fast() {
                any_interfaces = true;
            }
            current = ancestor.parent()?;
            superclasses.push(ancestor);
        }
        superclasses.reverse();

        let mut superinterfaces = Vec::new();
        if any_interfaces {
            let mut visited_interfaces = ahash::AHashSet::new();
            collect_all_superinterfaces(self, &mut visited_interfaces, &mut superinterfaces)?;
            for ancestor in &superclasses {
                collect_all_superinterfaces(
                    ancestor,
                    &mut visited_interfaces,
                    &mut superinterfaces,
                )?;
            }
        }

        if !hierarchy_has_foreign_loader(&self_loader, &superclasses, &superinterfaces)? {
            self.mark_homogeneous_loader_hierarchy();
            return Ok(());
        }

        // JVMS §5.4.2 part 1: methods declared by `self` overriding superclass/superinterface methods.
        let parent_for_iface = if self.is_interface() {
            self.parent()?
        } else {
            None
        };
        self.try_for_each_method(|method| -> Result<(), MethodResolutionError> {
            if method.is_static()
                || method.is_private()
                || method.name() == CONSTRUCTOR_NAME
                || method.name() == CLASS_INITIALIZER_NAME
            {
                return Ok(());
            }
            if self.is_interface() {
                if let Some(object) = &parent_for_iface
                    && let Some(obj_method) = object.method(method.name(), method.descriptor())
                    && obj_method.is_public()
                    && !obj_method.is_static()
                {
                    constrain_method_loaders(&self_loader, object, method)?;
                }
            } else {
                constrain_overridden_superclass_methods(self, &self_loader, &superclasses, method)?;
            }
            for interface in &superinterfaces {
                if let Some(iface_method) = interface.method(method.name(), method.descriptor())
                    && !iface_method.is_static()
                    && !iface_method.is_private()
                {
                    constrain_method_loaders(&self_loader, interface, method)?;
                }
            }
            Ok(())
        })?;

        // JVMS §5.4.2 part 2: superclass or default implementation inherited for a superinterface method.
        if !self.is_interface() && !superinterfaces.is_empty() {
            for interface in &superinterfaces {
                let Some(iface_loader) = interface.class_loader()? else {
                    continue;
                };
                interface.try_for_each_method(
                    |iface_method| -> Result<(), MethodResolutionError> {
                        if iface_method.is_static()
                            || iface_method.is_private()
                            || iface_method.name() == CONSTRUCTOR_NAME
                            || iface_method.name() == CLASS_INITIALIZER_NAME
                        {
                            return Ok(());
                        }
                        if self
                            .method(iface_method.name(), iface_method.descriptor())
                            .is_some_and(|m| !m.is_static() && !m.is_private())
                        {
                            return Ok(());
                        }
                        let inherited_super = superclasses.iter().rev().find(|ancestor| {
                            ancestor
                                .method(iface_method.name(), iface_method.descriptor())
                                .is_some_and(|m| m.is_public() && !m.is_static())
                        });
                        if let Some(declaring_super) = inherited_super {
                            constrain_method_loaders(&iface_loader, declaring_super, iface_method)?;
                        } else if let Ok(Some(default_target)) =
                            interface_method(self, iface_method.name(), iface_method.descriptor())
                        {
                            constrain_method_loaders(
                                &iface_loader,
                                &default_target.declaring_class,
                                iface_method,
                            )?;
                        }
                        Ok(())
                    },
                )?;
            }
        }

        Ok(())
    }
}

fn constrain_overridden_superclass_methods(
    class: &Class,
    self_loader: &Arc<crate::ClassLoader>,
    superclasses: &[Arc<Class>],
    method: &Method,
) -> Result<(), MethodResolutionError> {
    let mut ancestor_decls: Vec<(Arc<Class>, Arc<Method>)> = Vec::new();
    for ancestor in superclasses {
        if let Some(anc_method) = ancestor.method(method.name(), method.descriptor())
            && !anc_method.is_static()
            && !anc_method.is_private()
        {
            ancestor_decls.push((ancestor.clone(), anc_method));
        }
    }
    if ancestor_decls.is_empty() {
        return Ok(());
    }
    let mut overridden = vec![false; ancestor_decls.len()];
    for idx in (0..ancestor_decls.len()).rev() {
        let Some((anc, anc_method)) = ancestor_decls.get(idx) else {
            continue;
        };
        let is_overridden = can_override(class, anc, anc_method)?
            || is_transitively_overridden(&ancestor_decls, &overridden, idx, anc, anc_method)?;
        if is_overridden {
            if let Some(slot) = overridden.get_mut(idx) {
                *slot = true;
            }
            constrain_method_loaders(self_loader, anc, method)?;
        }
    }
    Ok(())
}

fn is_transitively_overridden(
    ancestor_decls: &[(Arc<Class>, Arc<Method>)],
    overridden: &[bool],
    idx: usize,
    anc: &Class,
    anc_method: &Method,
) -> Result<bool, MethodResolutionError> {
    for (later_idx, (later_anc, _)) in ancestor_decls.iter().enumerate().skip(idx + 1) {
        if overridden.get(later_idx).copied().unwrap_or(false)
            && can_override(later_anc, anc, anc_method)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn direct_supertypes_homogeneous_loader(
    class: &Class,
    self_loader: &Arc<crate::ClassLoader>,
) -> Result<bool, MethodResolutionError> {
    let parent_ok = match class.parent.read() {
        Ok(guard) => match guard.as_ref() {
            None => true,
            Some(p) => {
                p.is_homogeneous_loader_hierarchy()
                    && p.class_loader()?
                        .is_some_and(|l| Arc::ptr_eq(self_loader, &l))
            }
        },
        Err(error) => {
            return Err(MethodResolutionError::ClassLoaderError(
                crate::Error::PoisonedLock(error.to_string()),
            ));
        }
    };
    if !parent_ok {
        return Ok(false);
    }
    match class.interfaces.read() {
        Ok(guard) => {
            for iface in guard.iter() {
                if !iface.is_homogeneous_loader_hierarchy()
                    || !iface
                        .class_loader()?
                        .is_some_and(|l| Arc::ptr_eq(self_loader, &l))
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Err(error) => Err(MethodResolutionError::ClassLoaderError(
            crate::Error::PoisonedLock(error.to_string()),
        )),
    }
}

fn hierarchy_has_foreign_loader(
    self_loader: &Arc<crate::ClassLoader>,
    superclasses: &[Arc<Class>],
    superinterfaces: &[Arc<Class>],
) -> Result<bool, MethodResolutionError> {
    for ancestor in superclasses.iter().chain(superinterfaces) {
        if let Some(loader) = ancestor.class_loader()?
            && !Arc::ptr_eq(self_loader, &loader)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn collect_all_superinterfaces(
    class: &Arc<Class>,
    visited: &mut ahash::AHashSet<usize>,
    result: &mut Vec<Arc<Class>>,
) -> Result<(), MethodResolutionError> {
    for interface in class.interfaces()? {
        let ptr = Arc::as_ptr(&interface) as usize;
        if visited.insert(ptr) {
            result.push(interface.clone());
            collect_all_superinterfaces(&interface, visited, result)?;
        }
    }
    Ok(())
}

fn constrain_method_loaders(
    source: &Arc<crate::ClassLoader>,
    target_class: &Arc<Class>,
    method: &Method,
) -> Result<(), MethodResolutionError> {
    let Some(target) = target_class.class_loader()? else {
        return Ok(());
    };
    if Arc::ptr_eq(source, &target) {
        return Ok(());
    }
    for ty in method.parameters().iter().chain(method.return_type()) {
        let mut component = ty;
        while let FieldType::Array(inner) = component {
            component = inner;
        }
        if let FieldType::Object(name) = component {
            source.constrain(&target, name)?;
        }
    }
    Ok(())
}

fn validate_final_method_overrides(class: &Arc<Class>) -> Result<(), MethodResolutionError> {
    let Some(parent) = class.parent()? else {
        return Ok(());
    };
    let ancestor_bloom = if parent.is_linked() {
        parent.inherited_final_methods_bloom()
    } else {
        let mut bloom = 0u64;
        let mut cur = Some(Arc::clone(&parent));
        while let Some(anc) = cur {
            bloom |= anc.final_methods_bloom();
            cur = anc.parent()?;
        }
        bloom
    };
    if ancestor_bloom == 0 {
        return Ok(());
    }
    let mut ancestors: Option<Vec<Arc<Class>>> = None;
    class.try_for_each_method(|method| {
        if method.is_static()
            || method.is_private()
            || method.name() == CONSTRUCTOR_NAME
            || method.name() == CLASS_INITIALIZER_NAME
        {
            return Ok(());
        }
        let mask = Class::final_method_name_bloom(method.name());
        if (ancestor_bloom & mask) != mask {
            return Ok(());
        }
        let list = if let Some(list) = ancestors.as_ref() {
            list
        } else {
            let mut collected = Vec::new();
            let mut current = Some(Arc::clone(&parent));
            while let Some(ancestor) = current {
                current = ancestor.parent()?;
                if ancestor.has_final_instance_methods() {
                    collected.push(ancestor);
                }
            }
            ancestors.insert(collected)
        };
        for ancestor in list {
            if (ancestor.final_methods_bloom() & mask) != mask {
                continue;
            }
            if let Some(ancestor_method) = ancestor.method(method.name(), method.descriptor())
                && !ancestor_method.is_static()
                && !ancestor_method.is_private()
                && ancestor_method
                    .access_flags()
                    .contains(MethodAccessFlags::FINAL)
                && can_override(class, ancestor, &ancestor_method)?
            {
                return Err(MethodResolutionError::IncompatibleClassChange(
                    [
                        "class ",
                        class.name(),
                        " overrides final method ",
                        ancestor.name(),
                        ".",
                        method.name(),
                        method.descriptor(),
                    ]
                    .concat(),
                ));
            }
        }
        Ok(())
    })
}

fn validate_sealed_supertype(
    subclass: &Class,
    supertype: &Class,
) -> Result<(), MethodResolutionError> {
    if !supertype.is_sealed() {
        return Ok(());
    }
    let super_cf = supertype.class_file();
    let Some(permitted_indexes) = super_cf.attributes.iter().find_map(|attr| match attr {
        ristretto_classfile::attributes::Attribute::PermittedSubclasses {
            class_indexes, ..
        } => Some(class_indexes),
        _ => None,
    }) else {
        return Ok(());
    };
    let sub_name = subclass.java_name();
    let permitted = permitted_indexes.iter().any(|&index| {
        super_cf
            .constant_pool
            .try_get_class(index)
            .is_ok_and(|name| name == sub_name)
    });
    if !permitted {
        return Err(MethodResolutionError::IncompatibleClassChange(
            [
                "class ",
                subclass.name(),
                " cannot inherit from sealed class ",
                supertype.name(),
            ]
            .concat(),
        ));
    }
    let sub_module = subclass.module_name()?;
    let super_module = supertype.module_name()?;
    if sub_module != super_module {
        return Err(MethodResolutionError::IncompatibleClassChange(
            [
                "class ",
                subclass.name(),
                " cannot inherit from sealed class ",
                supertype.name(),
                " in a different module",
            ]
            .concat(),
        ));
    }
    if sub_module.is_none() && !subclass.same_runtime_package(supertype)? {
        return Err(MethodResolutionError::IncompatibleClassChange(
            [
                "class ",
                subclass.name(),
                " in unnamed module must share run-time package with sealed class ",
                supertype.name(),
            ]
            .concat(),
        ));
    }
    Ok(())
}

fn concrete_method(target: ResolvedMethod) -> Result<ResolvedMethod, MethodResolutionError> {
    if target.method.is_abstract() {
        return Err(MethodResolutionError::AbstractMethod(
            [
                "Method ",
                target.declaring_class.name(),
                ".",
                target.method.name(),
                " is abstract",
            ]
            .concat(),
        ));
    }
    Ok(target)
}

fn package_name(name: &str) -> &str {
    let name = if name.starts_with('[') {
        name.trim_start_matches('[')
            .strip_prefix('L')
            .unwrap_or(name)
            .trim_end_matches(';')
    } else {
        name
    };
    name.rsplit_once('/').map_or("", |(package, _)| package)
}

fn select_package_private_method(
    receiver: &Arc<Class>,
    resolved: &ResolvedMethod,
    name: &str,
    descriptor: &str,
) -> Result<ResolvedMethod, MethodResolutionError> {
    let mut hierarchy = Vec::new();
    let mut current = Some(receiver.clone());
    while let Some(class) = current {
        current = class.parent()?;
        hierarchy.push(class);
    }
    // Keep all eligible declarations: an intervening package-private method must not
    // hide an earlier public override when checking transitive overriding.
    let mut overrides: Vec<ResolvedMethod> = Vec::new();
    for class in hierarchy.into_iter().rev() {
        let Some(method) = class.method(name, descriptor) else {
            continue;
        };
        if method.is_static() || method.is_private() {
            continue;
        }
        let mut eligible = can_override(&class, &resolved.declaring_class, &resolved.method)?;
        if !eligible {
            for ancestor in &overrides {
                if can_override(&class, &ancestor.declaring_class, &ancestor.method)? {
                    eligible = true;
                    break;
                }
            }
        }
        if eligible {
            overrides.push(ResolvedMethod {
                declaring_class: class,
                method,
            });
        }
    }
    if let Some(target) = overrides.pop() {
        if !Arc::ptr_eq(&resolved.declaring_class, &target.declaring_class) {
            resolved
                .declaring_class
                .constrain_method_signature(&target.declaring_class, &target.method)?;
        }
        return Ok(target);
    }
    if let Some(target) = interface_method(receiver, name, descriptor)? {
        resolved
            .declaring_class
            .constrain_method_signature(&target.declaring_class, &target.method)?;
        return Ok(target);
    }
    Err(MethodResolutionError::AbstractMethod(
        [
            "Method ",
            name,
            descriptor,
            " has no implementation in ",
            receiver.name(),
        ]
        .concat(),
    ))
}

fn can_override(
    class: &Class,
    ancestor: &Class,
    method: &Method,
) -> Result<bool, MethodResolutionError> {
    if method.is_public() || method.access_flags().contains(MethodAccessFlags::PROTECTED) {
        return Ok(true);
    }
    if method.is_private() {
        return Ok(false);
    }
    Ok(class.same_runtime_package(ancestor)?)
}

fn interface_resolution_candidate(
    class: &Arc<Class>,
    name: &str,
    descriptor: &str,
) -> Result<Option<ResolvedMethod>, MethodResolutionError> {
    let candidates = maximally_specific_interface_methods(class, name, descriptor)?;
    // JVMS 5.4.3.3 and 5.4.3.4 prefer the unique non-abstract candidate when one
    // exists. Otherwise any eligible declaration can be resolved, even when
    // defaults conflict. Invocation selection checks the actual call target.
    Ok(candidates
        .iter()
        .find(|candidate| !candidate.method.is_abstract())
        .or_else(|| candidates.first())
        .cloned())
}

fn interface_method(
    class: &Arc<Class>,
    name: &str,
    descriptor: &str,
) -> Result<Option<ResolvedMethod>, MethodResolutionError> {
    let candidates = maximally_specific_interface_methods(class, name, descriptor)?;
    let mut concrete = candidates
        .iter()
        .filter(|candidate| !candidate.method.is_abstract());
    if let Some(target) = concrete.next() {
        if concrete.next().is_some() {
            return Err(MethodResolutionError::IncompatibleClassChange(
                [
                    "Conflicting interface defaults for ",
                    name,
                    descriptor,
                    " in ",
                    class.name(),
                ]
                .concat(),
            ));
        }
        return Ok(Some(target.clone()));
    }
    Ok(candidates.into_iter().next())
}

fn maximally_specific_interface_methods(
    class: &Arc<Class>,
    name: &str,
    descriptor: &str,
) -> Result<Vec<ResolvedMethod>, MethodResolutionError> {
    let mut interfaces = Vec::new();
    let mut current = Some(class.clone());
    while let Some(class) = current {
        interfaces.extend(class.interfaces()?);
        current = class.parent()?;
    }
    let mut visited = HashSet::new();
    let mut candidates = Vec::new();
    while let Some(interface) = interfaces.pop() {
        if !visited.insert(Arc::as_ptr(&interface)) {
            continue;
        }
        interfaces.extend(interface.interfaces()?);
        if let Some(method) = interface.method(name, descriptor)
            && !method.is_private()
            && !method.is_static()
        {
            candidates.push(ResolvedMethod {
                declaring_class: interface,
                method,
            });
        }
    }
    let mut shadowed = HashSet::new();
    for candidate in &candidates {
        let mut parents = candidate.declaring_class.interfaces()?;
        while let Some(parent) = parents.pop() {
            if shadowed.insert(Arc::as_ptr(&parent)) {
                parents.extend(parent.interfaces()?);
            }
        }
    }
    candidates.retain(|candidate| !shadowed.contains(&Arc::as_ptr(&candidate.declaring_class)));
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClassLoader, ClassPath};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_1_1, JAVA_8, JAVA_11, JAVA_17, JAVA_21,
    };

    fn launch_class(methods: &[(&str, MethodAccessFlags)]) -> crate::Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class("LaunchTest")?;
        let methods = methods
            .iter()
            .map(|(descriptor, flags)| {
                Ok(ristretto_classfile::Method {
                    access_flags: *flags,
                    name_index: constant_pool.add_utf8("main")?,
                    descriptor_index: constant_pool.add_utf8(descriptor)?,
                    ..Default::default()
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;
        Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool,
                this_class,
                methods,
                ..Default::default()
            },
        )
    }

    #[test]
    fn main_method_candidates_follow_runtime_version() -> Result<(), MethodResolutionError> {
        for access in [
            MethodAccessFlags::PUBLIC,
            MethodAccessFlags::PROTECTED,
            MethodAccessFlags::empty(),
            MethodAccessFlags::PRIVATE,
        ] {
            for static_flag in [MethodAccessFlags::empty(), MethodAccessFlags::STATIC] {
                for descriptor in ["()V", "([Ljava/lang/String;)V"] {
                    let flags = access | static_flag;
                    let class = launch_class(&[(descriptor, flags)])?;
                    for version in [JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25] {
                        let version = version.java();
                        let expected = if version >= JAVA_25.java() {
                            !flags.contains(MethodAccessFlags::PRIVATE)
                        } else {
                            descriptor == "([Ljava/lang/String;)V"
                                && flags
                                    .contains(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC)
                        };
                        assert_eq!(
                            class.resolve_main_method(version)?.is_some(),
                            expected,
                            "Java {version}: {flags} main{descriptor}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn main_method_prefers_arguments_and_skips_invalid_candidates()
    -> Result<(), MethodResolutionError> {
        for flags in [MethodAccessFlags::empty(), MethodAccessFlags::STATIC] {
            let class = launch_class(&[
                ("()V", MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC),
                ("([Ljava/lang/String;)V", flags),
            ])?;
            let target = class
                .resolve_main_method(JAVA_25.java())?
                .expect("entry point");
            assert_eq!(target.method.descriptor(), "([Ljava/lang/String;)V");
        }
        for (descriptor, flags) in [
            ("([Ljava/lang/String;)V", MethodAccessFlags::PRIVATE),
            ("([Ljava/lang/String;)I", MethodAccessFlags::PUBLIC),
            ("(Ljava/lang/String;)V", MethodAccessFlags::PUBLIC),
        ] {
            let invalid = launch_class(&[(descriptor, flags)])?;
            assert!(invalid.resolve_main_method(JAVA_25.java())?.is_none());
            let fallback =
                launch_class(&[(descriptor, flags), ("()V", MethodAccessFlags::PUBLIC)])?;
            let target = fallback
                .resolve_main_method(JAVA_25.java())?
                .expect("entry point");
            assert_eq!(target.method.descriptor(), "()V");
        }
        Ok(())
    }

    #[test]
    fn main_method_respects_inheritance_access() -> Result<(), MethodResolutionError> {
        for flags in [
            MethodAccessFlags::PUBLIC,
            MethodAccessFlags::PROTECTED,
            MethodAccessFlags::empty(),
            MethodAccessFlags::PRIVATE,
        ] {
            let base = class("pkg/Base", None, None, &[("main", flags)])?;
            let child = class("pkg/Child", Some(&base), None, &[])?;
            assert_eq!(
                child.resolve_main_method(JAVA_25.java())?.is_some(),
                !flags.contains(MethodAccessFlags::PRIVATE)
            );
            let foreign = class("other/Foreign", Some(&child), None, &[])?;
            let reentry = class("pkg/Reentry", Some(&foreign), None, &[])?;
            for launch_class in [foreign, reentry] {
                let target = launch_class.resolve_main_method(JAVA_25.java())?;
                assert_eq!(
                    target.is_some(),
                    flags.intersects(MethodAccessFlags::PUBLIC | MethodAccessFlags::PROTECTED)
                );
                if let Some(target) = target {
                    assert!(Arc::ptr_eq(&target.declaring_class, &base));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn classic_main_is_inherited_on_all_runtime_versions() -> Result<(), MethodResolutionError> {
        let base = launch_class(&[(
            "([Ljava/lang/String;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        )])?;
        let child = class("Child", Some(&base), None, &[])?;
        for version in [JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25] {
            let target = child
                .resolve_main_method(version.java())?
                .expect("inherited main");
            assert!(Arc::ptr_eq(&target.declaring_class, &base));
        }
        Ok(())
    }

    #[test]
    fn main_method_inherits_defaults_but_not_interface_statics() -> Result<(), MethodResolutionError>
    {
        for flags in [
            MethodAccessFlags::PUBLIC,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        ] {
            let base = interface("EntryPoint", vec![], &[("main", flags)])?;
            let child = class("Child", None, None, &[])?;
            child.set_interfaces(vec![base.clone()])?;
            assert!(base.resolve_main_method(JAVA_25.java())?.is_some());
            assert_eq!(
                child.resolve_main_method(JAVA_25.java())?.is_some(),
                !flags.contains(MethodAccessFlags::STATIC)
            );
            assert!(child.resolve_main_method(JAVA_21.java())?.is_none());
        }
        Ok(())
    }

    fn class(
        name: &str,
        parent: Option<&Arc<Class>>,
        loader: Option<&Arc<ClassLoader>>,
        methods: &[(&str, MethodAccessFlags)],
    ) -> crate::Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class(name)?;
        let super_class = parent.map_or(Ok(0), |parent| constant_pool.add_class(parent.name()))?;
        let methods = methods
            .iter()
            .map(|(name, flags)| {
                Ok(ristretto_classfile::Method {
                    access_flags: *flags,
                    name_index: constant_pool.add_utf8(name)?,
                    descriptor_index: constant_pool.add_utf8("()V")?,
                    ..Default::default()
                })
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let class = Class::from(
            loader.map(Arc::downgrade),
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool,
                this_class,
                super_class,
                methods,
                ..Default::default()
            },
        )?;
        class.set_parent(parent.cloned())?;
        Ok(class)
    }

    #[test]
    fn resolution_preserves_owner_without_changing_declaration_lookup()
    -> Result<(), MethodResolutionError> {
        let base = class(
            "Base",
            None,
            None,
            &[
                ("run", MethodAccessFlags::PUBLIC),
                (CONSTRUCTOR_NAME, MethodAccessFlags::PUBLIC),
                (CLASS_INITIALIZER_NAME, MethodAccessFlags::STATIC),
            ],
        )?;
        let leaf = class("Leaf", Some(&base), None, &[])?;
        assert!(leaf.method("run", "()V").is_none());
        assert!(leaf.try_get_method("run", "()V").is_err());
        let resolved = leaf.resolve_method("run", "()V")?;
        assert!(Arc::ptr_eq(&resolved.declaring_class, &base));
        assert!(Arc::ptr_eq(
            &resolved.method,
            &base.try_get_method("run", "()V")?
        ));
        for name in [CONSTRUCTOR_NAME, CLASS_INITIALIZER_NAME, "missing"] {
            assert!(matches!(
                leaf.resolve_method(name, "()V"),
                Err(MethodResolutionError::NoSuchMethod(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn selecting_an_override_honors_loader_boundaries_and_widened_access()
    -> Result<(), MethodResolutionError> {
        let first = ClassLoader::new("first", ClassPath::new(Vec::new()));
        let second = ClassLoader::new("second", ClassPath::new(Vec::new()));
        let base = class(
            "p/Base",
            None,
            Some(&first),
            &[
                ("run", MethodAccessFlags::empty()),
                ("hidden", MethodAccessFlags::PRIVATE),
                ("utility", MethodAccessFlags::STATIC),
            ],
        )?;
        let resolved = base.resolve_method("run", "()V")?;
        let foreign = class(
            "p/Foreign",
            Some(&base),
            Some(&second),
            &[("run", MethodAccessFlags::PUBLIC)],
        )?;
        assert!(Arc::ptr_eq(
            &base,
            &foreign.select_method(&resolved)?.declaring_class
        ));
        let bridge = class(
            "p/Bridge",
            Some(&foreign),
            Some(&first),
            &[("run", MethodAccessFlags::PROTECTED)],
        )?;
        let leaf = class(
            "q/Leaf",
            Some(&bridge),
            Some(&second),
            &[
                ("run", MethodAccessFlags::PUBLIC),
                ("hidden", MethodAccessFlags::PUBLIC),
            ],
        )?;
        assert!(Arc::ptr_eq(
            &leaf,
            &leaf.select_method(&resolved)?.declaring_class
        ));
        let hidden = base.resolve_method("hidden", "()V")?;
        assert!(Arc::ptr_eq(
            &base,
            &leaf.select_method(&hidden)?.declaring_class
        ));
        let utility = base.resolve_method("utility", "()V")?;
        assert!(matches!(
            leaf.select_method(&utility),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        Ok(())
    }

    #[test]
    fn selection_can_defer_abstract_target_rejection() -> Result<(), MethodResolutionError> {
        let base = class("Base", None, None, &[("run", MethodAccessFlags::PUBLIC)])?;
        let receiver = class(
            "AbstractReceiver",
            Some(&base),
            None,
            &[(
                "run",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let resolved = base.resolve_method("run", "()V")?;
        let selected = receiver.select_method(&resolved)?;
        assert!(Arc::ptr_eq(&selected.declaring_class, &receiver));
        assert!(selected.method.is_abstract());
        assert!(matches!(
            receiver.select_concrete_method(&resolved),
            Err(MethodResolutionError::AbstractMethod(_))
        ));
        Ok(())
    }

    fn interface(
        name: &str,
        parents: Vec<Arc<Class>>,
        methods: &[(&str, MethodAccessFlags)],
    ) -> crate::Result<Arc<Class>> {
        let mut class_file = class(name, None, None, methods)?.class_file().clone();
        class_file.access_flags |= ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT;
        let interface = Class::from(None, class_file)?;
        interface.set_interfaces(parents)?;
        Ok(interface)
    }

    #[test]
    fn interface_resolution_defers_default_conflicts_to_selection()
    -> Result<(), MethodResolutionError> {
        let methods = &[("run", MethodAccessFlags::PUBLIC)];
        let first = interface("First", vec![], methods)?;
        let second = interface("Second", vec![], methods)?;
        let combined = interface("Combined", vec![first.clone(), second.clone()], &[])?;
        let resolved = combined.resolve_method("run", "()V")?;
        assert!(
            Arc::ptr_eq(&resolved.declaring_class, &first)
                || Arc::ptr_eq(&resolved.declaring_class, &second)
        );

        let direct = class("Direct", None, None, methods)?;
        direct.set_interfaces(vec![combined.clone()])?;
        let base = class("Base", None, None, methods)?;
        let inherited = class("Inherited", Some(&base), None, &[])?;
        inherited.set_interfaces(vec![combined.clone()])?;
        for (receiver, owner) in [(&direct, &direct), (&inherited, &base)] {
            let selected = receiver.select_concrete_method(&resolved)?;
            assert!(Arc::ptr_eq(&selected.declaring_class, owner));
        }

        let missing = class("Missing", None, None, &[])?;
        missing.set_interfaces(vec![combined])?;
        assert!(matches!(
            missing.select_method(&resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        Ok(())
    }

    #[test]
    fn interface_resolution_prefers_the_unique_default() -> Result<(), MethodResolutionError> {
        let concrete = interface("Concrete", vec![], &[("run", MethodAccessFlags::PUBLIC)])?;
        let abstract_interface = interface(
            "Abstract",
            vec![],
            &[(
                "run",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let combined = interface("Combined", vec![concrete.clone(), abstract_interface], &[])?;
        let resolved = combined.resolve_interface_method("run", "()V")?;
        assert!(Arc::ptr_eq(&resolved.declaring_class, &concrete));
        Ok(())
    }

    #[test]
    fn class_resolution_defers_default_conflicts_to_selection() -> Result<(), MethodResolutionError>
    {
        let methods = &[("run", MethodAccessFlags::PUBLIC)];
        let first = interface("First", vec![], methods)?;
        let second = interface("Second", vec![], methods)?;
        let base = class("Base", None, None, &[])?;
        base.set_interfaces(vec![first, second])?;
        let child = class("Child", Some(&base), None, methods)?;
        let resolved = base.resolve_method("run", "()V")?;
        let selected = child.select_concrete_method(&resolved)?;
        assert!(Arc::ptr_eq(&selected.declaring_class, &child));
        assert!(matches!(
            base.select_concrete_method(&resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        assert!(matches!(
            base.select_special_method(&child, &resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        Ok(())
    }

    #[test]
    fn special_selection_uses_the_direct_superclass() -> Result<(), MethodResolutionError> {
        let methods = &[("run", MethodAccessFlags::PUBLIC)];
        let grandparent = class("Grandparent", None, None, methods)?;
        let parent = class("Parent", Some(&grandparent), None, methods)?;
        let resolved = grandparent.resolve_method("run", "()V")?;
        for (version, flags) in [
            (JAVA_1_1, ClassAccessFlags::empty()),
            (JAVA_1_1, ClassAccessFlags::SUPER),
            (JAVA_8, ClassAccessFlags::empty()),
        ] {
            let mut definition = class("Caller", None, None, methods)?.class_file().clone();
            definition.access_flags |= flags;
            definition.version = version;
            let caller = Class::from(None, definition)?;
            caller.set_parent(Some(parent.clone()))?;
            let selected = grandparent.select_special_method(&caller, &resolved)?;
            assert!(Arc::ptr_eq(&selected.declaring_class, &parent));
        }
        Ok(())
    }

    #[test]
    fn special_selection_checks_interface_conflicts_and_abstract_redeclarations()
    -> Result<(), MethodResolutionError> {
        let methods = &[("run", MethodAccessFlags::PUBLIC)];
        let first = interface("First", vec![], methods)?;
        let second = interface("Second", vec![], methods)?;
        let combined = interface("Combined", vec![first.clone(), second], &[])?;
        let caller = class("Caller", None, None, methods)?;
        caller.set_interfaces(vec![combined.clone()])?;
        let resolved = combined.resolve_method("run", "()V")?;
        assert!(matches!(
            combined.select_special_method(&caller, &resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        let single = interface("Single", vec![first.clone()], &[])?;
        let resolved = single.resolve_method("run", "()V")?;
        let selected = single.select_special_method(&caller, &resolved)?;
        assert!(Arc::ptr_eq(&selected.declaring_class, &first));

        let abstract_interface = interface(
            "Abstract",
            vec![first],
            &[(
                "run",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let resolved = abstract_interface.resolve_method("run", "()V")?;
        assert!(matches!(
            abstract_interface.select_special_method(&caller, &resolved),
            Err(MethodResolutionError::AbstractMethod(_))
        ));
        Ok(())
    }

    #[test]
    fn sealed_hierarchies_compare_permitted_names_modules_and_defining_loaders()
    -> Result<(), Box<dyn std::error::Error>> {
        use ristretto_classfile::attributes::Attribute;

        let loader = ClassLoader::new("first", ClassPath::new(Vec::new()));
        let other = ClassLoader::new("second", ClassPath::new(Vec::new()));
        for is_interface in [false, true] {
            let mut file = class("pkg/Base", None, Some(&loader), &[])?
                .class_file()
                .clone()
                .into_owned();
            if is_interface {
                file.access_flags |= ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT;
            }
            file.attributes.push(Attribute::PermittedSubclasses {
                name_index: file.constant_pool.add_utf8("PermittedSubclasses")?,
                class_indexes: vec![
                    file.constant_pool.add_class("pkg/Allowed")?,
                    file.constant_pool.add_class("other/Allowed")?,
                ],
            });
            let base = Class::from(Some(Arc::downgrade(&loader)), file)?;
            for (name, defining_loader, module, base_module, allowed) in [
                ("pkg/Allowed", &loader, None, None, true),
                ("pkg/Allowed", &other, None, None, false),
                ("other/Allowed", &loader, None, None, false),
                ("pkg/Other", &loader, None, None, false),
                ("other/Allowed", &loader, Some("demo"), Some("demo"), true),
                ("other/Allowed", &loader, Some("other"), Some("demo"), false),
            ] {
                let child = class(name, None, Some(defining_loader), &[])?;
                if is_interface {
                    child.set_interfaces(vec![base.clone()])?;
                } else {
                    child.set_parent(Some(base.clone()))?;
                }
                child.set_module_name(module.map(str::to_string))?;
                base.set_module_name(base_module.map(str::to_string))?;
                let result = child.validate_hierarchy();
                if allowed {
                    result?;
                } else {
                    assert!(
                        matches!(
                            result,
                            Err(MethodResolutionError::IncompatibleClassChange(_))
                        ),
                        "{name}: {result:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn runtime_packages_use_loader_identity_and_complete_package_names() -> crate::Result<()> {
        let first_loader = ClassLoader::new("same name", ClassPath::new(Vec::new()));
        let second_loader = ClassLoader::new("same name", ClassPath::new(Vec::new()));
        let first = class("pkg/First", None, Some(&first_loader), &[])?;
        let same = class("pkg/Other", None, Some(&first_loader), &[])?;
        let foreign = class("pkg/Other", None, Some(&second_loader), &[])?;
        let different = class("Lpkg/Other", None, Some(&first_loader), &[])?;
        assert!(first.same_runtime_package(&same)?);
        assert!(!first.same_runtime_package(&foreign)?);
        assert!(!first.same_runtime_package(&different)?);
        Ok(())
    }

    fn class_with_descriptors(
        name: &str,
        parent: Option<&Arc<Class>>,
        loader: Option<&Arc<ClassLoader>>,
        is_interface: bool,
        methods: &[(&str, &str, MethodAccessFlags)],
    ) -> crate::Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class(name)?;
        let super_class = match parent {
            Some(parent) => constant_pool.add_class(parent.name())?,
            None => 0,
        };
        let mut parsed_methods = Vec::with_capacity(methods.len());
        for &(method_name, descriptor, flags) in methods {
            parsed_methods.push(ristretto_classfile::Method {
                access_flags: flags,
                name_index: constant_pool.add_utf8(method_name)?,
                descriptor_index: constant_pool.add_utf8(descriptor)?,
                ..Default::default()
            });
        }
        let access_flags = if is_interface {
            ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT
        } else {
            ClassAccessFlags::PUBLIC
        };
        let class = Class::from(
            loader.map(Arc::downgrade),
            ClassFile {
                version: JAVA_8,
                access_flags,
                constant_pool,
                this_class,
                super_class,
                methods: parsed_methods,
                ..Default::default()
            },
        )?;
        if let Some(parent) = parent {
            class.set_parent(Some(parent.clone()))?;
        }
        Ok(class)
    }

    #[test]
    fn overriding_loading_constraints_check_return_param_array_and_non_overrides()
    -> Result<(), Box<dyn std::error::Error>> {
        let parent_loader = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        let child_loader = ClassLoader::new("child", ClassPath::new(Vec::new()));
        let token_parent = class_with_descriptors("Token", None, Some(&parent_loader), false, &[])?;
        let token_child = class_with_descriptors("Token", None, Some(&child_loader), false, &[])?;
        parent_loader.record_initiated(&token_parent)?;
        child_loader.record_initiated(&token_child)?;

        for (base_name, sub_name, method_name, descriptor) in [
            ("BaseRet", "SubRet", "get", "()LToken;"),
            ("BaseParam", "SubParam", "put", "(LToken;)V"),
            ("BaseArr", "SubArr", "arr", "([[LToken;)V"),
        ] {
            let base = class_with_descriptors(
                base_name,
                None,
                Some(&parent_loader),
                false,
                &[(method_name, descriptor, MethodAccessFlags::PUBLIC)],
            )?;
            let sub = class_with_descriptors(
                sub_name,
                Some(&base),
                Some(&child_loader),
                false,
                &[(method_name, descriptor, MethodAccessFlags::PUBLIC)],
            )?;
            assert!(matches!(
                sub.enforce_overriding_loading_constraints(),
                Err(MethodResolutionError::ClassLoaderError(
                    crate::Error::LoadingConstraint(_)
                ))
            ));
        }

        // Private and static methods do NOT override and must not impose loading constraints.
        let base_non_override = class_with_descriptors(
            "BaseNonOverride",
            None,
            Some(&parent_loader),
            false,
            &[
                ("priv", "()LToken;", MethodAccessFlags::PRIVATE),
                (
                    "stat",
                    "()LToken;",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                ),
            ],
        )?;
        let sub_non_override = class_with_descriptors(
            "SubNonOverride",
            Some(&base_non_override),
            Some(&child_loader),
            false,
            &[
                ("priv", "()LToken;", MethodAccessFlags::PRIVATE),
                (
                    "stat",
                    "()LToken;",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                ),
            ],
        )?;
        sub_non_override.enforce_overriding_loading_constraints()?;
        Ok(())
    }

    #[test]
    fn overriding_loading_constraints_check_interfaces_inherited_impls_and_lazy_binding()
    -> Result<(), Box<dyn std::error::Error>> {
        let parent_loader = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        let child_loader = ClassLoader::new("child", ClassPath::new(Vec::new()));
        let token_parent = class_with_descriptors("Token", None, Some(&parent_loader), false, &[])?;
        let token_child = class_with_descriptors("Token", None, Some(&child_loader), false, &[])?;
        parent_loader.record_initiated(&token_parent)?;
        child_loader.record_initiated(&token_child)?;

        // Interface method override conflict
        let iface = class_with_descriptors(
            "Iface",
            None,
            Some(&parent_loader),
            true,
            &[(
                "make",
                "()LToken;",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let impl_cls = class_with_descriptors(
            "ImplCls",
            None,
            Some(&child_loader),
            false,
            &[("make", "()LToken;", MethodAccessFlags::PUBLIC)],
        )?;
        impl_cls.set_interfaces(vec![iface.clone()])?;
        assert!(matches!(
            impl_cls.enforce_overriding_loading_constraints(),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));

        // Inherited superclass public implementation of superinterface method (JVMS §5.4.2 part 2)
        let super_impl = class_with_descriptors(
            "SuperImpl",
            None,
            Some(&child_loader),
            false,
            &[("make", "()LToken;", MethodAccessFlags::PUBLIC)],
        )?;
        let bridge_loader = ClassLoader::new("bridge", ClassPath::new(Vec::new()));
        let inheriting = class_with_descriptors(
            "Inheriting",
            Some(&super_impl),
            Some(&bridge_loader),
            false,
            &[],
        )?;
        inheriting.set_interfaces(vec![iface])?;
        assert!(matches!(
            inheriting.enforce_overriding_loading_constraints(),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));

        // Lazy constraint recording: link before Token is loaded, then reject conflicting load.
        let lazy_parent = ClassLoader::new("lazy_parent", ClassPath::new(Vec::new()));
        let lazy_child = ClassLoader::new("lazy_child", ClassPath::new(Vec::new()));
        let lazy_base = class_with_descriptors(
            "LazyBase",
            None,
            Some(&lazy_parent),
            false,
            &[("get", "()LLazyToken;", MethodAccessFlags::PUBLIC)],
        )?;
        let lazy_sub = class_with_descriptors(
            "LazySub",
            Some(&lazy_base),
            Some(&lazy_child),
            false,
            &[("get", "()LLazyToken;", MethodAccessFlags::PUBLIC)],
        )?;
        lazy_sub.enforce_overriding_loading_constraints()?;
        let lazy_tok_a = class_with_descriptors("LazyToken", None, Some(&lazy_parent), false, &[])?;
        let lazy_tok_b = class_with_descriptors("LazyToken", None, Some(&lazy_child), false, &[])?;
        lazy_parent.record_initiated(&lazy_tok_a)?;
        assert!(matches!(
            lazy_child.record_initiated(&lazy_tok_b),
            Err(crate::Error::LoadingConstraint(_))
        ));
        // Valid delegation (same Arc<Class>) succeeds.
        lazy_child.record_initiated(&lazy_tok_a)?;
        Ok(())
    }

    #[tokio::test]
    async fn loading_constraints_enforced_for_fields_overrides_and_selection()
    -> Result<(), Box<dyn std::error::Error>> {
        use ristretto_classfile::{BaseType, FieldType};

        let loader_a = ClassLoader::new("loader_a", ClassPath::new(Vec::new()));
        let loader_b = ClassLoader::new("loader_b", ClassPath::new(Vec::new()));
        let loader_c = ClassLoader::new("loader_c", ClassPath::new(Vec::new()));

        let token_a = class("Token", None, Some(&loader_a), &[])?;
        let token_b = class("Token", None, Some(&loader_b), &[])?;
        loader_a.register(token_a).await?;
        loader_b.register(token_b).await?;

        // 1. Field loading constraint (JVMS §5.4.3.2)
        let holder = class("Holder", None, Some(&loader_a), &[])?;
        let bad_caller = class("BadCaller", None, Some(&loader_b), &[])?;
        let good_caller = class("GoodCaller", None, Some(&loader_a), &[])?;
        let token_field = FieldType::Object(ristretto_classfile::JavaString::from("Token"));
        assert!(
            good_caller
                .constrain_field_type(&holder, &token_field)
                .is_ok()
        );
        assert!(
            bad_caller
                .constrain_field_type(&holder, &FieldType::Base(BaseType::Int))
                .is_ok()
        );
        assert!(matches!(
            bad_caller.constrain_field_type(&holder, &token_field),
            Err(crate::Error::LoadingConstraint(_))
        ));

        // 2. Class preparation method overriding constraint (JVMS §5.4.2 clause 1)
        let base = class_with_descriptors(
            "Base",
            None,
            Some(&loader_a),
            false,
            &[("accept", "(LToken;)V", MethodAccessFlags::PUBLIC)],
        )?;
        let bad_sub = class_with_descriptors(
            "BadSub",
            Some(&base),
            Some(&loader_b),
            false,
            &[("accept", "(LToken;)V", MethodAccessFlags::PUBLIC)],
        )?;
        assert!(matches!(
            bad_sub.enforce_overriding_loading_constraints(),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));

        // 3. Dispatch selection constraint (JVMS §5.4.6)
        let resolved_base = base.resolve_method("accept", "(LToken;)V")?;
        assert!(matches!(
            bad_sub.select_method(&resolved_base),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));

        // 4. Inherited superclass implementing a superinterface method (JVMS §5.4.2 clause 2 & §5.4.6)
        let super_impl = class_with_descriptors(
            "SuperImpl",
            None,
            Some(&loader_a),
            false,
            &[("produce", "()LToken;", MethodAccessFlags::PUBLIC)],
        )?;
        let iface = class_with_descriptors(
            "IProducer",
            None,
            Some(&loader_b),
            true,
            &[(
                "produce",
                "()LToken;",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let bridge =
            class_with_descriptors("BridgeSub", Some(&super_impl), Some(&loader_c), false, &[])?;
        bridge.set_interfaces(vec![iface.clone()])?;
        assert!(matches!(
            bridge.enforce_overriding_loading_constraints(),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));
        let resolved_iface = iface.resolve_method("produce", "()LToken;")?;
        assert!(matches!(
            bridge.select_method(&resolved_iface),
            Err(MethodResolutionError::ClassLoaderError(
                crate::Error::LoadingConstraint(_)
            ))
        ));

        // 5. Compatible loaders pass preparation and selection cleanly
        let good_sub = class_with_descriptors(
            "GoodSub",
            Some(&base),
            Some(&loader_a),
            false,
            &[("accept", "(LToken;)V", MethodAccessFlags::PUBLIC)],
        )?;
        good_sub.enforce_overriding_loading_constraints()?;
        let selected = good_sub.select_method(&resolved_base)?;
        assert!(Arc::ptr_eq(&selected.declaring_class, &good_sub));
        Ok(())
    }

    #[test]
    fn test_selection_and_hierarchy_error_paths() -> Result<(), MethodResolutionError> {
        let object = class_with_descriptors("java/lang/Object", None, None, false, &[])?;
        let base_other = class_with_descriptors("pkg/Base", Some(&object), None, false, &[])?;

        // 1. validate_hierarchy: interface with non-Object superclass & class extending interface.
        let bad_iface = class_with_descriptors("pkg/BadIface", Some(&base_other), None, true, &[])?;
        assert!(matches!(
            bad_iface.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        let real_iface = class_with_descriptors("pkg/Iface", Some(&object), None, true, &[])?;
        let bad_class =
            class_with_descriptors("pkg/BadClass", Some(&real_iface), None, false, &[])?;
        assert!(matches!(
            bad_class.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));

        // 2. select_special_method rejects static methods.
        let with_static = class_with_descriptors(
            "pkg/WithStatic",
            Some(&object),
            None,
            false,
            &[(
                "s",
                "()V",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            )],
        )?;
        let resolved_static = with_static.resolve_method("s", "()V")?;
        assert!(matches!(
            with_static.select_special_method(&with_static, &resolved_static),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));

        // 3. select_method returns AbstractMethod when no implementation exists on receiver.
        let abs_iface = class_with_descriptors(
            "pkg/AbsIface",
            Some(&object),
            None,
            true,
            &[(
                "m",
                "()V",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            )],
        )?;
        let resolved_abs = abs_iface.resolve_method("m", "()V")?;
        assert!(matches!(
            base_other.select_method(&resolved_abs),
            Err(MethodResolutionError::AbstractMethod(_))
        ));

        // 4. select_package_private_method falls back to interface default and returns AbstractMethod.
        let pp_base = class_with_descriptors(
            "pkg/PpBase",
            Some(&object),
            None,
            false,
            &[("p", "()V", MethodAccessFlags::ABSTRACT)],
        )?;
        let resolved_pp = pp_base.resolve_method("p", "()V")?;
        let pp_sub = class_with_descriptors("other/PpSub", Some(&object), None, false, &[])?;
        assert!(matches!(
            pp_sub.select_method(&resolved_pp),
            Err(MethodResolutionError::AbstractMethod(_))
        ));
        let default_iface = class_with_descriptors(
            "other/DefaultIface",
            Some(&object),
            None,
            true,
            &[("p", "()V", MethodAccessFlags::PUBLIC)],
        )?;
        let pp_with_default =
            class_with_descriptors("other/PpWithDefault", Some(&object), None, false, &[])?;
        pp_with_default.set_interfaces(vec![default_iface.clone()])?;
        let selected_default = pp_with_default.select_method(&resolved_pp)?;
        assert!(Arc::ptr_eq(
            &selected_default.declaring_class,
            &default_iface
        ));

        // 5. package_name handles array descriptors.
        assert_eq!(package_name("[Ljava/lang/String;"), "java/lang");
        assert_eq!(package_name("[[I"), "");
        Ok(())
    }

    #[test]
    fn test_select_method_returns_redefined_method_after_apply_redefinition()
    -> Result<(), MethodResolutionError> {
        let object = class_with_descriptors("java/lang/Object", None, None, false, &[])?;
        let class = class_with_descriptors(
            "pkg/RedefTarget",
            Some(&object),
            None,
            false,
            &[
                ("pubMethod", "()V", MethodAccessFlags::PUBLIC),
                ("pkgMethod", "()V", MethodAccessFlags::empty()),
            ],
        )?;
        let pre_pub = class.resolve_method("pubMethod", "()V")?;
        let pre_pkg = class.resolve_method("pkgMethod", "()V")?;
        assert!(Arc::ptr_eq(&pre_pub.declaring_class, &class));
        assert!(Arc::ptr_eq(&pre_pkg.declaring_class, &class));

        // Redefine `pkg/RedefTarget` with a new ClassFile preserving the same methods.
        let replacement = class.current_class_file().as_ref().clone();
        assert_eq!(class.apply_redefinition(replacement, None)?, 1);

        let live_pub = class
            .method("pubMethod", "()V")
            .expect("redefined pubMethod");
        let live_pkg = class
            .method("pkgMethod", "()V")
            .expect("redefined pkgMethod");
        assert!(!Arc::ptr_eq(&pre_pub.method, &live_pub));
        assert!(!Arc::ptr_eq(&pre_pkg.method, &live_pkg));

        // Calling select_method with a stale pre-redefinition ResolvedMethod on the redefined
        // class itself must return the live redefined Method, not short-circuit to the stale one.
        let selected_pub = class.select_method(&pre_pub)?;
        assert!(Arc::ptr_eq(&selected_pub.declaring_class, &class));
        assert!(Arc::ptr_eq(&selected_pub.method, &live_pub));

        let selected_pkg = class.select_method(&pre_pkg)?;
        assert!(Arc::ptr_eq(&selected_pkg.declaring_class, &class));
        assert!(Arc::ptr_eq(&selected_pkg.method, &live_pkg));
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_interface_missing_final_hierarchy_transitive_override_and_array_constraints()
    -> Result<(), MethodResolutionError> {
        use ristretto_classfile::ClassAccessFlags;

        let object = class_with_descriptors("java/lang/Object", None, None, false, &[])?;

        // 1. resolve_interface_method returns NoSuchMethod when absent.
        let iface = class_with_descriptors("pkg/EmptyIface", Some(&object), None, true, &[])?;
        assert!(matches!(
            iface.resolve_interface_method("missing", "()V"),
            Err(MethodResolutionError::NoSuchMethod(_))
        ));

        // 2. validate_hierarchy rejects inheriting from a final class and implementing a non-interface.
        let mut final_cp = ConstantPool::new();
        let final_idx = final_cp
            .add_class("pkg/FinalBase")
            .map_err(crate::Error::from)?;
        let final_base = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
                constant_pool: final_cp,
                this_class: final_idx,
                ..Default::default()
            },
        )?;
        final_base.set_parent(Some(object.clone()))?;
        let sub_of_final =
            class_with_descriptors("pkg/SubFinal", Some(&final_base), None, false, &[])?;
        assert!(matches!(
            sub_of_final.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));

        let bad_impl = class_with_descriptors("pkg/BadImpl", Some(&object), None, false, &[])?;
        bad_impl.set_interfaces(vec![object.clone()])?;
        assert!(matches!(
            bad_impl.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));

        // 3. Overriding a final method fails enforce_overriding_loading_constraints / validate_final_overrides.
        let base_final_m = class_with_descriptors(
            "pkg/BaseFinalMethod",
            Some(&object),
            None,
            false,
            &[
                (
                    "locked",
                    "()V",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
                ),
                ("secret", "()V", MethodAccessFlags::PRIVATE),
            ],
        )?;
        let overrides_final = class_with_descriptors(
            "pkg/OverridesFinal",
            Some(&base_final_m),
            None,
            false,
            &[("locked", "()V", MethodAccessFlags::PUBLIC)],
        )?;
        assert!(matches!(
            overrides_final.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        // Overriding a private method is NOT an override (`can_override` returns Ok(false)).
        let hides_private = class_with_descriptors(
            "pkg/HidesPrivate",
            Some(&base_final_m),
            None,
            false,
            &[("secret", "()V", MethodAccessFlags::PUBLIC)],
        )?;
        hides_private.validate_hierarchy()?;

        // 4. Transitive override across packages (`p1/A` pkg-private -> `p1/B` public -> `p2/C` public)
        //    plus multi-dimensional array descriptor parameter `([[LToken;)V`.
        let loader_a = ClassLoader::new("loader-a", ClassPath::new(Vec::new()));
        let loader_b = ClassLoader::new("loader-b", ClassPath::new(Vec::new()));
        let a_cls = class_with_descriptors(
            "p1/TransA",
            Some(&object),
            Some(&loader_a),
            false,
            &[("act", "([[LToken;)V", MethodAccessFlags::empty())],
        )?;
        let b_cls = class_with_descriptors(
            "p1/TransB",
            Some(&a_cls),
            Some(&loader_a),
            false,
            &[("act", "([[LToken;)V", MethodAccessFlags::PUBLIC)],
        )?;
        let c_cls = class_with_descriptors(
            "p2/TransC",
            Some(&b_cls),
            Some(&loader_b),
            false,
            &[("act", "([[LToken;)V", MethodAccessFlags::PUBLIC)],
        )?;
        // Should exercise `is_transitively_overridden` and array stripping in `constrain_method_loaders`.
        c_cls.enforce_overriding_loading_constraints()?;

        // 5. Exercise resolve_interface_method, select_method, select_special_method,
        //    same_runtime_package, validate_hierarchy (sealed + interface parent + linked bloom),
        //    constrain_field_type, and enforce_overriding_loading_constraints (all branches).
        let obj_with_to_string = class_with_descriptors(
            "java/lang/Object",
            None,
            Some(&loader_a),
            false,
            &[
                (
                    "toString",
                    "()Ljava/lang/String;",
                    MethodAccessFlags::PUBLIC,
                ),
                (
                    "finalOp",
                    "()V",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
                ),
            ],
        )?;
        obj_with_to_string.finalize_field_layout()?;
        let iface_super = class_with_descriptors(
            "p1/ISuper",
            Some(&obj_with_to_string),
            Some(&loader_a),
            true,
            &[
                ("defM", "()V", MethodAccessFlags::PUBLIC),
                (
                    "absM",
                    "()V",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                ),
                (
                    "statM",
                    "()V",
                    MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                ),
            ],
        )?;
        let iface_sub = class_with_descriptors(
            "p1/ISub",
            Some(&obj_with_to_string),
            Some(&loader_b),
            true,
            &[(
                "toString",
                "()Ljava/lang/String;",
                MethodAccessFlags::PUBLIC,
            )],
        )?;
        iface_sub.set_interfaces(vec![iface_super.clone()])?;

        // resolve_interface_method: direct, Object method, superinterface, NoSuchMethod.
        assert_eq!(
            iface_sub
                .resolve_interface_method("toString", "()Ljava/lang/String;")?
                .declaring_class
                .name(),
            "p1/ISub"
        );
        assert_eq!(
            iface_super
                .resolve_interface_method("toString", "()Ljava/lang/String;")?
                .declaring_class
                .name(),
            "java/lang/Object"
        );
        assert_eq!(
            iface_sub
                .resolve_interface_method("defM", "()V")?
                .declaring_class
                .name(),
            "p1/ISuper"
        );
        assert!(matches!(
            iface_sub.resolve_interface_method("missing", "()V"),
            Err(MethodResolutionError::NoSuchMethod(_))
        ));

        // select_method & select_special_method: static, private, interface default, abstract, ACC_SUPER.
        let stat_resolved = iface_super.resolve_interface_method("statM", "()V")?;
        assert!(matches!(
            iface_super.select_method(&stat_resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        assert!(matches!(
            iface_super.select_special_method(&iface_super, &stat_resolved),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        let def_resolved = iface_super.resolve_interface_method("defM", "()V")?;
        let abs_resolved = iface_super.resolve_interface_method("absM", "()V")?;
        let impl_c = class_with_descriptors(
            "p2/ImplC",
            Some(&obj_with_to_string),
            Some(&loader_b),
            false,
            &[
                ("<init>", "()V", MethodAccessFlags::PUBLIC),
                ("privM", "()V", MethodAccessFlags::PRIVATE),
            ],
        )?;
        impl_c.set_interfaces(vec![iface_sub.clone()])?;
        assert_eq!(
            impl_c.select_method(&def_resolved)?.declaring_class.name(),
            "p1/ISuper"
        );
        assert!(matches!(
            impl_c.select_concrete_method(&abs_resolved),
            Err(MethodResolutionError::AbstractMethod(_))
        ));
        let priv_resolved = impl_c.resolve_method("privM", "()V")?;
        assert_eq!(
            impl_c.select_method(&priv_resolved)?.declaring_class.name(),
            "p2/ImplC"
        );
        let init_resolved = impl_c.resolve_method("<init>", "()V")?;
        assert_eq!(
            impl_c
                .select_special_method(&impl_c, &init_resolved)?
                .declaring_class
                .name(),
            "p2/ImplC"
        );
        assert_eq!(
            impl_c
                .select_special_method(&impl_c, &def_resolved)?
                .declaring_class
                .name(),
            "p1/ISuper"
        );
        assert!(matches!(
            impl_c.select_special_method(&impl_c, &abs_resolved),
            Err(MethodResolutionError::AbstractMethod(_))
        ));

        // ACC_SUPER: caller extends impl_c extends obj_with_to_string; calling Object.toString starts at impl_c.
        let child_c = class_with_descriptors(
            "p2/ChildC",
            Some(&impl_c),
            Some(&loader_b),
            false,
            &[("finalOp", "()V", MethodAccessFlags::PUBLIC)],
        )?;
        let ts_resolved = obj_with_to_string.resolve_method("toString", "()Ljava/lang/String;")?;
        assert_eq!(
            obj_with_to_string
                .select_special_method(&child_c, &ts_resolved)?
                .declaring_class
                .name(),
            "java/lang/Object"
        );

        // validate_hierarchy: interface with non-Object parent, linked parent bloom final override.
        let bad_iface = class_with_descriptors("p1/BadIface", Some(&impl_c), None, true, &[])?;
        assert!(matches!(
            bad_iface.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));
        assert!(matches!(
            child_c.validate_hierarchy(),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        ));

        // enforce_overriding_loading_constraints: homogeneous fast path, interface overriding Object,
        // inherited superclass method & default interface method for superinterface.
        obj_with_to_string.enforce_overriding_loading_constraints()?;
        let same_loader_sub = class_with_descriptors(
            "p1/SameLoaderSub",
            Some(&obj_with_to_string),
            Some(&loader_a),
            false,
            &[],
        )?;
        same_loader_sub.enforce_overriding_loading_constraints()?;
        iface_sub.enforce_overriding_loading_constraints()?;
        impl_c.enforce_overriding_loading_constraints()?;

        // constrain_field_type with array descriptor across distinct loaders.
        let arr_ft = FieldType::Array(Box::new(FieldType::Object(
            ristretto_classfile::JavaString::from("p1/Tok"),
        )));
        obj_with_to_string.constrain_field_type(&impl_c, &arr_ft)?;
        obj_with_to_string.constrain_field_type(&same_loader_sub, &arr_ft)?;

        // same_runtime_package: same pkg same loader, same pkg diff loader, diff pkg.
        assert!(a_cls.same_runtime_package(&b_cls)?);
        assert!(!iface_super.same_runtime_package(&iface_sub)?);
        assert!(!a_cls.same_runtime_package(&c_cls)?);
        Ok(())
    }
}
