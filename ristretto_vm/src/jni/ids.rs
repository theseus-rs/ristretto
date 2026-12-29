//! Stable per-VM `jmethodID` and `jfieldID` registries.
//!
//! Entries are heap-allocated once per unique `(declaring_class, member_name, descriptor, is_static)`
//! and retained for the lifetime of the owning [`JniRuntime`](super::state::JniRuntime), giving
//! lock-free O(1) dereferencing on every field access and method call while freeing all allocations
//! cleanly on VM drop.

#![expect(
    unsafe_code,
    reason = "jmethodID and jfieldID are opaque C pointers to VM-owned immutable metadata"
)]

use super::types::{jfieldID, jmethodID};
use parking_lot::RwLock;
use ristretto_classfile::FieldAccessFlags;
use ristretto_classloader::{Class, Field, Method};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Arc;

/// Immutable metadata behind a `jmethodID`.
#[derive(Debug)]
pub(crate) struct MethodIdEntry {
    pub(crate) declaring_class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) is_static: bool,
}

/// Immutable metadata behind a `jfieldID`.
#[derive(Debug)]
pub(crate) struct FieldIdEntry {
    pub(crate) declaring_class: Arc<Class>,
    pub(crate) field: Arc<Field>,
    pub(crate) name: String,
    pub(crate) is_static: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct MemberKey {
    class_ptr: usize,
    name: String,
    descriptor: String,
    is_static: bool,
}

/// Per-VM cache and arena for `jmethodID` and `jfieldID` pointers.
#[derive(Debug, Default)]
pub(crate) struct IdRegistry {
    methods: RwLock<HashMap<MemberKey, usize>>,
    fields: RwLock<HashMap<MemberKey, usize>>,
    /// All allocated `MethodIdEntry` raw pointers for O(1) validation (`-Xcheck:jni`) and cleanup.
    method_ptrs: RwLock<HashSet<usize>>,
    /// All allocated `FieldIdEntry` raw pointers for O(1) validation (`-Xcheck:jni`) and cleanup.
    field_ptrs: RwLock<HashSet<usize>>,
}

impl IdRegistry {
    /// Interns and returns the canonical `jmethodID` for `(declaring_class, method)`.
    pub(crate) fn intern_method(
        &self,
        declaring_class: Arc<Class>,
        method: Arc<Method>,
    ) -> jmethodID {
        let key = MemberKey {
            class_ptr: Arc::as_ptr(&declaring_class) as usize,
            name: method.name().to_string(),
            descriptor: method.descriptor().to_string(),
            is_static: method.is_static(),
        };
        if let Some(&addr) = self.methods.read().get(&key) {
            return std::ptr::with_exposed_provenance_mut::<c_void>(addr);
        }
        let mut map = self.methods.write();
        if let Some(&addr) = map.get(&key) {
            return std::ptr::with_exposed_provenance_mut::<c_void>(addr);
        }
        let is_static = method.is_static();
        let entry = Box::new(MethodIdEntry {
            declaring_class,
            method,
            is_static,
        });
        let raw = Box::into_raw(entry);
        let addr = raw.expose_provenance();
        map.insert(key, addr);
        self.method_ptrs.write().insert(addr);
        raw.cast::<c_void>()
    }

    /// Interns and returns the canonical `jfieldID` for `(declaring_class, field)`.
    pub(crate) fn intern_field(&self, declaring_class: Arc<Class>, field: Arc<Field>) -> jfieldID {
        let is_static = field.access_flags().contains(FieldAccessFlags::STATIC);
        let key = MemberKey {
            class_ptr: Arc::as_ptr(&declaring_class) as usize,
            name: field.name().to_string(),
            descriptor: field.field_type().descriptor(),
            is_static,
        };
        if let Some(&addr) = self.fields.read().get(&key) {
            return std::ptr::with_exposed_provenance_mut::<c_void>(addr);
        }
        let mut map = self.fields.write();
        if let Some(&addr) = map.get(&key) {
            return std::ptr::with_exposed_provenance_mut::<c_void>(addr);
        }
        let name = field.name().to_string();
        let entry = Box::new(FieldIdEntry {
            declaring_class,
            field,
            name,
            is_static,
        });
        let raw = Box::into_raw(entry);
        let addr = raw.expose_provenance();
        map.insert(key, addr);
        self.field_ptrs.write().insert(addr);
        raw.cast::<c_void>()
    }

    /// Validates whether `id` was issued by this registry (used by `-Xcheck:jni`).
    #[must_use]
    pub(crate) fn contains_method(&self, id: jmethodID) -> bool {
        if id.is_null() {
            return false;
        }
        let addr = id.addr();
        self.method_ptrs.read().contains(&addr)
    }

    /// Validates whether `id` was issued by this registry (used by `-Xcheck:jni`).
    #[must_use]
    pub(crate) fn contains_field(&self, id: jfieldID) -> bool {
        if id.is_null() {
            return false;
        }
        let addr = id.addr();
        self.field_ptrs.read().contains(&addr)
    }

    /// Dereferences a `jmethodID` produced by [`Self::intern_method`].
    ///
    /// # Safety
    /// `id` must be a non-null `jmethodID` previously returned by this live `IdRegistry`.
    #[expect(
        clippy::unused_self,
        reason = "ties returned reference lifetime to live IdRegistry borrow"
    )]
    pub(crate) unsafe fn resolve_method(&self, id: jmethodID) -> Option<&MethodIdEntry> {
        if id.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `id` was returned by `intern_method` on this live registry.
        Some(unsafe { &*id.cast::<MethodIdEntry>() })
    }

    /// Dereferences a `jfieldID` produced by [`Self::intern_field`].
    ///
    /// # Safety
    /// `id` must be a non-null `jfieldID` previously returned by this live `IdRegistry`.
    #[expect(
        clippy::unused_self,
        reason = "ties returned reference lifetime to live IdRegistry borrow"
    )]
    pub(crate) unsafe fn resolve_field(&self, id: jfieldID) -> Option<&FieldIdEntry> {
        if id.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `id` was returned by `intern_field` on this live registry.
        Some(unsafe { &*id.cast::<FieldIdEntry>() })
    }
}

impl Drop for IdRegistry {
    fn drop(&mut self) {
        let method_ptrs = std::mem::take(self.method_ptrs.get_mut());
        for addr in method_ptrs {
            let ptr = std::ptr::with_exposed_provenance_mut::<MethodIdEntry>(addr);
            // SAFETY: Every address in `method_ptrs` was produced by `Box::into_raw` once.
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
        let field_ptrs = std::mem::take(self.field_ptrs.get_mut());
        for addr in field_ptrs {
            let ptr = std::ptr::with_exposed_provenance_mut::<FieldIdEntry>(addr);
            // SAFETY: Every address in `field_ptrs` was produced by `Box::into_raw` once.
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use std::ptr::null_mut;

    #[tokio::test]
    async fn id_registry_intern_lookup_and_null_handling() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let thread = vm.primordial_thread().await?;
        let integer_cls = thread.class("java/lang/Integer").await?;
        let method = integer_cls.try_get_method("intValue", "()I")?;
        let field = integer_cls.declared_field("value")?;

        let registry = IdRegistry::default();
        assert!(!registry.contains_method(null_mut()));
        assert!(!registry.contains_field(null_mut()));

        let mid1 = registry.intern_method(Arc::clone(&integer_cls), Arc::clone(&method));
        let mid2 = registry.intern_method(Arc::clone(&integer_cls), method);
        assert_eq!(mid1, mid2);
        assert!(registry.contains_method(mid1));

        let fid1 = registry.intern_field(Arc::clone(&integer_cls), Arc::clone(&field));
        let fid2 = registry.intern_field(integer_cls, field);
        assert_eq!(fid1, fid2);
        assert!(registry.contains_field(fid1));

        // SAFETY: `mid1`, `fid1` were issued by `registry`; null pointers return `None`.
        unsafe {
            assert!(registry.resolve_method(null_mut()).is_none());
            assert!(registry.resolve_field(null_mut()).is_none());
            assert!(registry.resolve_method(mid1).is_some());
            assert!(registry.resolve_field(fid1).is_some());
        }
        Ok(())
    }
}
