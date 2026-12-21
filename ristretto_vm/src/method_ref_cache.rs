//! Method reference cache for invoke instructions.
//!
//! This module provides a thread-safe cache for resolved method references. JPMS access checks
//! are performed at resolution time (once per method ref), not at each invocation.
//!
//! # JPMS Enforcement
//!
//! JPMS (Java Platform Module System) access is enforced at **resolution/link time**, not per
//! invoke instruction execution. When a method reference is first resolved:
//!
//! 1. The declaring class is loaded and resolved
//! 2. **JPMS gates are checked** (readability + exports) before member access checks
//! 3. Normal Java access rules are applied (public/protected/package/private)
//! 4. The resolved method is cached for subsequent invocations
//!
//! This ensures:
//! - Fast "steady state" execution without module checks per call
//! - Correct error semantics (`IllegalAccessError` at resolution, not at call)
//! - Compliance with JVM specification behavior

use crate::Error::InternalError;
use crate::JavaError::IllegalAccessError;
use crate::intrinsic_methods::{BoundIntrinsic, MethodRegistry};
use crate::reference_cache::ReferenceCache;
use ahash::AHashSet;
use ristretto_classfile::{FieldType, JavaStr, MethodAccessFlags};
use ristretto_classloader::{
    Class, ClassHeapValue, Method, POLYMORPHIC_METHODS, ResolvedMethod, Value,
};
use ristretto_gc::ObjectHeader;
use std::sync::{Arc, OnceLock};

#[inline]
#[must_use]
pub(crate) fn method_can_inline_interpret(
    method: &Method,
    intrinsic: Option<BoundIntrinsic>,
) -> bool {
    intrinsic.is_none()
        && !method.is_native()
        && !method.is_scoped_memory_access()
        && !method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
}

#[inline]
#[must_use]
pub(crate) fn is_object_init_method(class: &Class, method: &Method) -> bool {
    class.name() == "java/lang/Object" && method.name() == "<init>" && method.descriptor() == "()V"
}

/// Cached special-invocation target with precomputed fast-dispatch metadata.
#[derive(Debug, Clone)]
pub(crate) struct SpecialTarget {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) intrinsic: Option<BoundIntrinsic>,
    pub(crate) can_inline_interpret: bool,
    pub(crate) is_object_init: bool,
}

/// The kind of method invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeKind {
    /// invokestatic; static method call
    Static,
    /// invokespecial; constructor, private, or super call
    Special,
    /// invokevirtual; virtual method dispatch
    Virtual,
    /// invokeinterface; interface method dispatch
    Interface,
}

/// A successfully resolved method reference.
///
/// This contains all information needed to invoke the method without
/// re-resolving or re-checking access.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Precomputed resolution metadata flags avoid per-invocation method checks"
)]
#[derive(Debug)]
pub struct ResolvedMethodRef {
    /// Symbolic target, which can differ from the method declaring class.
    pub referenced_class: Arc<Class>,
    /// Checked receiver targets, published only after successful dispatch.
    pub dispatch: ReceiverCache,
    /// Successful special selection for this caller's symbolic reference.
    special_target: OnceLock<SpecialTarget>,
    /// The class that declares the method.
    pub declaring_class: Arc<Class>,
    /// The resolved method.
    pub method: Arc<Method>,
    /// Intrinsic bound to this actual target in the owning VM, including a cached miss.
    pub(crate) intrinsic: Option<BoundIntrinsic>,
    /// Precomputed check: non-intrinsic, non-native, non-synchronized, non-scoped interpreted target.
    pub(crate) can_inline_interpret: bool,
    /// Whether this target is `java/lang/Object.<init>()V`.
    pub(crate) is_object_init: bool,
    /// The kind of invocation.
    pub invoke_kind: InvokeKind,
    /// Method name (cached for error messages).
    pub method_name: String,
    /// Method descriptor (cached for error messages).
    pub method_descriptor: String,
    /// Whether this is a polymorphic method (e.g., `MethodHandle.invoke`). Cached to avoid
    /// `HashMap` lookup at invocation time.
    pub is_polymorphic: bool,
    /// Caller-resolved signature of a signature-polymorphic invocation.
    pub(crate) call_site_type: Option<ClassHeapValue>,
    /// Number of parameters to pop from the operand stack. For polymorphic methods, this is
    /// computed from the call site descriptor. For regular methods, this is the method's declared
    /// parameter count.
    pub param_count: usize,
    /// Whether the method has a return value to push onto the operand stack. For polymorphic
    /// methods, this is computed from the call site descriptor. For regular methods, this is
    /// whether the method has a return type.
    pub has_return_type: bool,
}

impl ResolvedMethodRef {
    /// Creates a new resolved method reference.
    ///
    /// Computes and caches polymorphic method information to avoid runtime lookups.
    ///
    /// # Arguments
    ///
    /// * `declaring_class` - The class that declares the method
    /// * `method` - The resolved method
    /// * `invoke_kind` - The kind of invocation
    /// * `method_descriptor` - The call site descriptor (may differ from method's for polymorphic methods)
    #[must_use]
    pub(crate) fn new(
        referenced_class: Arc<Class>,
        declaring_class: Arc<Class>,
        method: Arc<Method>,
        invoke_kind: InvokeKind,
        method_descriptor: String,
        intrinsic: Option<BoundIntrinsic>,
    ) -> Self {
        let method_name = method.name().to_string();

        // Check if this is a polymorphic method (cached lookup)
        let is_polymorphic = POLYMORPHIC_METHODS
            .get(&(declaring_class.name(), method.name()))
            .is_some();

        // Compute param_count and has_return_type once during resolution
        let (param_count, has_return_type) = if is_polymorphic {
            // For polymorphic methods, parse the call site descriptor
            let d = JavaStr::cow_from_str(&method_descriptor);
            match FieldType::parse_method_descriptor(&d).ok() {
                Some((params, return_type)) => (params.len(), return_type.is_some()),
                // Fallback to method's declared parameters if parsing fails
                None => (method.parameters().len(), method.return_type().is_some()),
            }
        } else {
            (method.parameters().len(), method.return_type().is_some())
        };

        let can_inline_interpret = method_can_inline_interpret(&method, intrinsic);
        let is_object_init = is_object_init_method(&declaring_class, &method);

        Self {
            referenced_class,
            dispatch: ReceiverCache::default(),
            special_target: OnceLock::new(),
            declaring_class,
            method,
            intrinsic,
            can_inline_interpret,
            is_object_init,
            invoke_kind,
            method_name,
            method_descriptor,
            is_polymorphic,
            call_site_type: None,
            param_count,
            has_return_type,
        }
    }

    /// Returns `true` if a signature-polymorphic call-site `MethodType` is attached to this entry.
    #[inline]
    pub(crate) fn has_call_site_type(&self) -> bool {
        self.call_site_type.is_some()
    }

    /// Returns the rooted `MethodType` for a signature-polymorphic call site, if any.
    #[inline]
    pub(crate) fn call_site_type_value(&self) -> Option<Value> {
        self.call_site_type
            .as_ref()
            .and_then(ClassHeapValue::to_value)
    }

    /// Visits any unrooted heap references stored in this resolved method reference.
    pub(crate) fn visit_heap_refs(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        if let Some(site_type) = &self.call_site_type {
            let hdr = site_type.raw_header();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
    }

    /// Returns `true` if any cached class pointer in this entry belongs to `unloaded_class_ptrs`.
    pub(crate) fn references_unloaded_classes(
        &self,
        unloaded_class_ptrs: &AHashSet<usize>,
    ) -> bool {
        if unloaded_class_ptrs.contains(&(Arc::as_ptr(&self.referenced_class) as usize))
            || unloaded_class_ptrs.contains(&(Arc::as_ptr(&self.declaring_class) as usize))
        {
            return true;
        }
        if let Some(special) = self.special_target.get()
            && unloaded_class_ptrs.contains(&(Arc::as_ptr(&special.class) as usize))
        {
            return true;
        }
        self.dispatch
            .references_unloaded_classes(unloaded_class_ptrs)
    }

    /// Borrow an already-selected special target with zero refcounting or VM upgrades.
    #[inline]
    #[must_use]
    pub(crate) fn special_target_fast(&self) -> Option<&SpecialTarget> {
        self.special_target.get()
    }

    /// Select after checking the receiver for null, and cache only successful selections.
    pub(crate) fn select_special_ref(
        &self,
        caller: &Arc<Class>,
        registry: &MethodRegistry,
    ) -> crate::Result<&SpecialTarget> {
        if let Some(target) = self.special_target.get() {
            return Ok(target);
        }
        let resolved = ResolvedMethod {
            declaring_class: self.declaring_class.clone(),
            method: self.method.clone(),
        };
        let target = self
            .referenced_class
            .select_special_method(caller, &resolved)?;
        let intrinsic = registry.bind(target.declaring_class.name(), &target.method)?;
        let can_inline_interpret = method_can_inline_interpret(&target.method, intrinsic);
        let is_object_init = is_object_init_method(&target.declaring_class, &target.method);
        Ok(self.special_target.get_or_init(|| SpecialTarget {
            class: target.declaring_class,
            method: target.method,
            intrinsic,
            can_inline_interpret,
            is_object_init,
        }))
    }

    /// Select after checking the receiver for null, and cache only successful selections.
    pub(crate) fn select_special(
        &self,
        caller: &Arc<Class>,
        registry: &MethodRegistry,
    ) -> crate::Result<(ResolvedMethod, Option<BoundIntrinsic>)> {
        let target = self.select_special_ref(caller, registry)?;
        Ok((
            ResolvedMethod {
                declaring_class: target.class.clone(),
                method: target.method.clone(),
            },
            target.intrinsic,
        ))
    }
}

/// Each invocation kind is validated independently, even when bytecodes share a CP index.
#[derive(Debug, Default)]
pub struct MethodRefEntry {
    r#static: OnceLock<Arc<ResolvedMethodRef>>,
    special: OnceLock<Arc<ResolvedMethodRef>>,
    r#virtual: OnceLock<Arc<ResolvedMethodRef>>,
    interface: OnceLock<Arc<ResolvedMethodRef>>,
}

impl MethodRefEntry {
    fn slot(&self, kind: InvokeKind) -> &OnceLock<Arc<ResolvedMethodRef>> {
        match kind {
            InvokeKind::Static => &self.r#static,
            InvokeKind::Special => &self.special,
            InvokeKind::Virtual => &self.r#virtual,
            InvokeKind::Interface => &self.interface,
        }
    }

    pub fn get(&self, kind: InvokeKind) -> Option<&Arc<ResolvedMethodRef>> {
        self.slot(kind).get()
    }

    pub fn store(&self, resolved: Arc<ResolvedMethodRef>) -> Arc<ResolvedMethodRef> {
        self.slot(resolved.invoke_kind)
            .get_or_init(|| resolved)
            .clone()
    }

    /// Visits unrooted heap references across all populated invoke kinds in this slot.
    pub(crate) fn visit_heap_refs(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        for slot in [
            &self.r#static,
            &self.special,
            &self.r#virtual,
            &self.interface,
        ] {
            if let Some(resolved) = slot.get() {
                resolved.visit_heap_refs(visit);
            }
        }
    }

    /// Returns `true` if any populated invoke slot references an unloaded class.
    pub(crate) fn references_unloaded_classes(
        &self,
        unloaded_class_ptrs: &AHashSet<usize>,
    ) -> bool {
        [
            &self.r#static,
            &self.special,
            &self.r#virtual,
            &self.interface,
        ]
        .into_iter()
        .any(|slot| {
            slot.get()
                .is_some_and(|r| r.references_unloaded_classes(unloaded_class_ptrs))
        })
    }
}

/// VM-owned tables retain caller classes so addresses cannot be reused while cached.
pub(crate) type MethodRefCache = ReferenceCache<MethodRefEntry>;

/// A receiver target whose invocation checks have already succeeded.
#[derive(Debug, Clone)]
pub struct ReceiverTarget {
    pub receiver_type_id: u32,
    pub receiver_class: Arc<Class>,
    pub class: Arc<Class>,
    pub method: Arc<Method>,
    /// Intrinsic bound to this actual target in the owning VM, including a cached miss.
    pub(crate) intrinsic: Option<BoundIntrinsic>,
    /// Precomputed check: non-intrinsic, non-native, non-synchronized, non-scoped interpreted target.
    pub can_inline_interpret: bool,
}

/// The first slot is monomorphic; seven additional slots cover polymorphic OOP hierarchies
/// (such as UI component trees and collection implementations). Once full, misses use normal
/// lookup without replacing or growing the cache.
#[derive(Debug, Default)]
pub struct ReceiverCache {
    targets: [OnceLock<ReceiverTarget>; Self::CAPACITY],
}

impl ReceiverCache {
    /// Maximum number of distinct concrete receiver classes cached inline per call site.
    pub const CAPACITY: usize = 8;
    pub fn get(&self, receiver_class: &Arc<Class>) -> Option<&ReceiverTarget> {
        self.get_by_ref(receiver_class.as_ref())
    }

    #[inline]
    pub fn get_by_type_id(&self, tid: u32) -> Option<&ReceiverTarget> {
        self.get_slot_by_type_id(tid).map(|(_, target)| target)
    }

    #[inline]
    pub fn get_slot_by_type_id(&self, tid: u32) -> Option<(u8, &ReceiverTarget)> {
        if tid == 0 {
            return None;
        }
        for (idx, slot) in self.targets.iter().enumerate() {
            let target = slot.get()?;
            if target.receiver_type_id == tid {
                #[expect(clippy::cast_possible_truncation, reason = "targets has 8 slots")]
                return Some((idx as u8, target));
            }
        }
        None
    }

    #[inline]
    pub fn get_slot_by_ref(&self, receiver_class: &Class) -> Option<(u8, &ReceiverTarget)> {
        let ptr = std::ptr::from_ref(receiver_class);
        for (idx, slot) in self.targets.iter().enumerate() {
            let target = slot.get()?;
            if std::ptr::eq(Arc::as_ptr(&target.receiver_class), ptr) {
                #[expect(clippy::cast_possible_truncation, reason = "targets has 8 slots")]
                return Some((idx as u8, target));
            }
        }
        None
    }

    #[inline]
    pub fn get_slot(&self, idx: u8) -> Option<&ReceiverTarget> {
        self.targets.get(usize::from(idx))?.get()
    }

    #[inline]
    pub fn get_by_ref(&self, receiver_class: &Class) -> Option<&ReceiverTarget> {
        self.get_slot_by_ref(receiver_class)
            .map(|(_, target)| target)
    }

    pub fn store(&self, mut target: ReceiverTarget) {
        // Avoid pinning ephemeral unloadable receiver/target subclasses in a permanent
        // (non-unloadable) caller's receiver cache, preventing `Arc<Class>` retention across
        // long-running frames during class unloading.
        if target.receiver_class.is_unloadable() || target.class.is_unloadable() {
            return;
        }
        for slot in &self.targets {
            if let Some(cached) = slot.get() {
                if Arc::ptr_eq(&cached.receiver_class, &target.receiver_class) {
                    return;
                }
                continue;
            }
            match slot.set(target) {
                Ok(()) => return,
                Err(value) => {
                    // Another thread may just have published this same receiver.
                    if slot.get().is_some_and(|cached| {
                        Arc::ptr_eq(&cached.receiver_class, &value.receiver_class)
                    }) {
                        return;
                    }
                    target = value;
                }
            }
        }
    }

    /// Returns `true` if any cached receiver or dispatch target class is in `unloaded_class_ptrs`.
    pub(crate) fn references_unloaded_classes(
        &self,
        unloaded_class_ptrs: &AHashSet<usize>,
    ) -> bool {
        self.targets.iter().any(|slot| {
            slot.get().is_some_and(|target| {
                unloaded_class_ptrs.contains(&(Arc::as_ptr(&target.receiver_class) as usize))
                    || unloaded_class_ptrs.contains(&(Arc::as_ptr(&target.class) as usize))
            })
        })
    }
}

/// Cached error information for failed method resolution.
#[derive(Debug, Clone)]
pub struct MethodRefError {
    /// The error kind.
    pub kind: MethodRefErrorKind,
    /// Descriptive error message.
    pub message: String,
}

/// Kinds of method resolution errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodRefErrorKind {
    /// JPMS: Module does not read target module.
    ModuleNotReadable,
    /// JPMS: Package is not exported.
    PackageNotExported,
    /// Java access: Member not accessible (private/protected/package).
    MemberNotAccessible,
    /// Method not found.
    NoSuchMethod,
    /// Class/interface mismatch.
    IncompatibleClassChange,
    /// Other internal error.
    InternalError,
}

impl MethodRefError {
    /// Creates a new method ref error.
    #[must_use]
    pub fn new(kind: MethodRefErrorKind, message: String) -> Self {
        Self { kind, message }
    }

    /// Converts this error to a VM error.
    pub fn to_vm_error(&self) -> crate::Error {
        use crate::JavaError::{IncompatibleClassChangeError, NoSuchMethodError};

        match self.kind {
            MethodRefErrorKind::ModuleNotReadable
            | MethodRefErrorKind::PackageNotExported
            | MethodRefErrorKind::MemberNotAccessible => {
                IllegalAccessError(self.message.clone()).into()
            }
            MethodRefErrorKind::NoSuchMethod => NoSuchMethodError(self.message.clone()).into(),
            MethodRefErrorKind::IncompatibleClassChange => {
                IncompatibleClassChangeError(self.message.clone()).into()
            }
            MethodRefErrorKind::InternalError => InternalError(self.message.clone()),
        }
    }
}
