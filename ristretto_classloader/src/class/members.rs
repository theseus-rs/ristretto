//! Field, method, mirror object, constant-pool patch, and hierarchy accessors for `Class`.

use super::{Class, MethodLookup, POLYMORPHIC_METHODS, StaticFieldStorage};
use crate::Error::{FieldNotFound, MethodNotFound, PoisonedLock};
use crate::field::FieldKey;
use crate::{ClassHeapValue, Field, Method, Result, Value};
use ahash::AHashMap;
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, FieldType, MethodAccessFlags,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Class {
    /// Get storage for a static field declared in this class, by its local static-field index.
    ///
    /// # Errors
    /// Returns an error for an invalid index.
    pub fn static_storage(&self, index: usize) -> Result<Arc<StaticFieldStorage>> {
        self.static_values
            .get(index)
            .cloned()
            .ok_or_else(|| FieldNotFound {
                class_name: self.name().to_owned(),
                field_name: index.to_string(),
            })
    }

    /// Get the declared fields for the class. The fields are returned in the order they are defined
    /// in the class file.
    #[must_use]
    pub fn declared_fields(&self) -> Vec<Arc<Field>> {
        let mut fields = self
            .static_fields
            .iter()
            .chain(self.object_fields.iter())
            .cloned()
            .collect::<Vec<_>>();
        // Sort the fields by field index to ensure the order is consistent with the order they are
        // defined in the class file.
        fields.sort_by_key(|field| field.offset());
        fields
    }

    /// Get a declared field by key.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn declared_field<K: FieldKey>(&self, key: K) -> Result<Arc<Field>> {
        let declared_fields = self.declared_fields();
        if let Some((_index, field)) = key.get_field(&declared_fields) {
            return Ok(field.clone());
        }
        let Some(parent) = &self.parent()? else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        let Ok(field) = parent.declared_field(key) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        Ok(field)
    }

    /// Resolve a field by name and optional descriptor, visiting direct superinterfaces
    /// before the superclass as specified by JVMS 5.4.3.2.
    ///
    /// # Errors
    /// Returns an error if the class hierarchy cannot be read.
    pub fn resolve_field(
        self: &Arc<Self>,
        name: &str,
        ty: Option<&FieldType>,
    ) -> Result<Option<(Arc<Self>, Arc<Field>)>> {
        if let Some(field) = self
            .static_fields
            .iter()
            .chain(&self.object_fields)
            .find(|field| field.name() == name && ty.is_none_or(|ty| field.field_type() == ty))
        {
            return Ok(Some((self.clone(), field.clone())));
        }
        for interface in self.interfaces()? {
            if let Some(found) = interface.resolve_field(name, ty)? {
                return Ok(Some(found));
            }
        }
        match self.parent()? {
            Some(parent) => parent.resolve_field(name, ty),
            None => Ok(None),
        }
    }

    /// Resolve a field by name and raw JVM descriptor bytes without allocating a [`FieldType`],
    /// visiting direct superinterfaces before the superclass as specified by JVMS §5.4.3.2.
    ///
    /// # Errors
    /// Returns an error if the class hierarchy cannot be read.
    pub fn resolve_field_by_descriptor(
        self: &Arc<Self>,
        name: &str,
        descriptor: &[u8],
    ) -> Result<Option<(Arc<Self>, Arc<Field>)>> {
        if let Some(field) = self
            .static_fields
            .iter()
            .chain(&self.object_fields)
            .find(|field| field.name() == name && field.field_type().matches_descriptor(descriptor))
        {
            return Ok(Some((self.clone(), field.clone())));
        }
        for interface in self.interfaces()? {
            if let Some(found) = interface.resolve_field_by_descriptor(name, descriptor)? {
                return Ok(Some(found));
            }
        }
        match self.parent()? {
            Some(parent) => parent.resolve_field_by_descriptor(name, descriptor),
            None => Ok(None),
        }
    }

    /// Get the static fields declared in this class.
    ///
    /// Static fields are:
    /// - Allocated and zeroed during class loading
    /// - Compile-time constants are set from `ConstantValue` attributes during preparation
    /// - Non-constant fields are assigned by `<clinit>` during initialization
    ///
    /// This does NOT include inherited static fields from parent classes.
    #[must_use]
    pub fn static_fields(&self) -> &[Arc<Field>] {
        &self.static_fields
    }

    /// Get a static field by key.
    ///
    /// Searches this class and the class hierarchy for the static field.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn static_field<K: FieldKey>(&self, key: K) -> Result<Arc<Field>> {
        if let Some((_index, field)) = key.get_field(&self.static_fields) {
            return Ok(field.clone());
        }

        if let Some(parent) = &self.parent()?
            && let Ok(field) = parent.static_field(key)
        {
            return Ok(field);
        }

        Err(FieldNotFound {
            class_name: self.name().to_string(),
            field_name: key.to_string(),
        })
    }

    /// Get static field and value lock by key.
    ///
    /// # Errors
    ///
    /// if the field cannot be found.
    pub fn static_field_value<K: FieldKey>(
        &self,
        key: K,
    ) -> Result<(Arc<Field>, Arc<StaticFieldStorage>)> {
        if let Some((index, field)) = key.get_field(&self.static_fields)
            && let Some(value_lock) = self.static_values.get(index)
        {
            return Ok((field.clone(), value_lock.clone()));
        }

        if let Some(parent) = &self.parent()?
            && let Ok((field, value)) = parent.static_field_value(key)
        {
            return Ok((field, value));
        }

        Err(FieldNotFound {
            class_name: self.name().to_string(),
            field_name: key.to_string(),
        })
    }

    /// Get a static field value by key.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn static_value<K: FieldKey>(&self, key: K) -> Result<Value> {
        if let Ok((field, storage)) = self.static_field_value(key) {
            let ordering = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
                Ordering::SeqCst
            } else {
                Ordering::Acquire
            };
            return storage.load_ordered(ordering);
        }

        if let Some(parent) = &self.parent()?
            && let Ok(value) = parent.static_value(key)
        {
            return Ok(value);
        }

        Err(FieldNotFound {
            class_name: self.name().to_string(),
            field_name: key.to_string(),
        })
    }

    /// Get a static field value declared directly on this class (does not search superclasses).
    ///
    /// # Errors
    ///
    /// if the field is not declared on this class.
    pub fn declared_static_value<K: FieldKey>(&self, key: K) -> Result<Value> {
        let Some((index, field)) = key.get_field(&self.static_fields) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        let Some(storage) = self.static_values.get(index) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        let ordering = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            Ordering::Acquire
        };
        storage.load_ordered(ordering)
    }

    /// Set a static field value declared directly on this class (does not search superclasses).
    ///
    /// # Errors
    ///
    /// if the field is not declared on this class or the value fails type checks.
    pub fn set_declared_static_value<K: FieldKey>(&self, key: K, value: Value) -> Result<()> {
        let Some((index, field)) = key.get_field(&self.static_fields) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        let Some(storage) = self.static_values.get(index) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: key.to_string(),
            });
        };
        let value = field.checked_value(value)?;
        let ordering = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            Ordering::Release
        };
        storage.store_ordered(value, ordering)
    }

    /// Set a static field value.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn set_static_value<K: FieldKey>(&self, key: K, value: Value) -> Result<()> {
        let (field, storage) = self.static_field_value(key)?;
        let value = field.checked_value(value)?;
        let ordering = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            Ordering::Release
        };
        storage.store_ordered(value, ordering)
    }

    /// Set a static field value without checking field constraints.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn set_static_value_unchecked<K: FieldKey>(&self, key: K, value: Value) -> Result<()> {
        let (field, storage) = self.static_field_value(key)?;
        let ordering = if field.access_flags().contains(FieldAccessFlags::VOLATILE) {
            Ordering::SeqCst
        } else {
            Ordering::Release
        };
        storage.store_ordered(value, ordering)
    }

    /// Returns `true` if this class declares at least one non-static `final` field.
    #[inline]
    #[must_use]
    pub const fn has_final_instance_fields(&self) -> bool {
        self.has_final_instance_fields
    }

    /// Get the object fields for this class.
    ///
    /// # Errors
    ///
    /// if there is an issue accessing the parent class due to a poisoned lock.
    #[must_use]
    pub fn object_fields(&self) -> &[Arc<Field>] {
        &self.object_fields
    }

    /// Get all object fields in the class hierarchy, including those from parent classes.
    ///
    /// # Errors
    ///
    /// if there is an issue accessing the parent class due to a poisoned lock.
    pub fn all_object_fields(&self) -> Result<Vec<Arc<Field>>> {
        Ok(self.object_field_layout()?.into_owned())
    }

    pub(super) fn build_object_fields(&self) -> Result<Vec<Arc<Field>>> {
        let mut fields = Vec::with_capacity(self.object_fields.len());
        // Collect fields in reverse layout order while walking towards the root. Reversing the
        // result preserves declaration order within each class without a separate hierarchy Vec.
        fields.extend(self.object_fields.iter().rev().cloned());
        let mut current_class = self.parent()?;
        while let Some(class) = current_class {
            fields.extend(class.object_fields().iter().rev().cloned());
            current_class = class.parent()?;
        }
        fields.reverse();
        Ok(fields)
    }

    /// Instance field offset by name.  This is primarily used by the Unsafe class that references
    /// instance fields by offset.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn object_field_offset<S: AsRef<str>>(&self, name: S) -> Result<usize> {
        let name = name.as_ref().to_string();
        let fields = self.object_field_layout()?;
        for (offset, field) in fields.iter().enumerate().rev() {
            if field.name() == name {
                return Ok(offset);
            }
        }
        Err(FieldNotFound {
            class_name: self.name().to_string(),
            field_name: name,
        })
    }

    /// Flat in-object byte offset (`>= HEADER_SIZE`) of a named instance field, used by
    /// `Unsafe.objectFieldOffset1` and `MethodHandleNatives.objectFieldOffset`.
    ///
    /// # Errors
    /// Returns `FieldNotFound` if the field does not exist in this class hierarchy.
    pub fn object_field_byte_offset<S: AsRef<str>>(&self, name: S) -> Result<usize> {
        let slot = self.object_field_offset(name)?;
        let (byte_offset, _) = self.field_byte_offset(slot)?;
        Ok(byte_offset as usize)
    }

    /// Get a list of field names in the class hierarchy.
    ///
    /// # Errors
    ///
    /// if there is an issue accessing the parent class.
    pub(super) fn field_names(&self) -> Result<Vec<String>> {
        let mut field_names = Vec::new();
        let mut parent = self.parent()?;
        while let Some(class) = parent {
            for field in class.declared_fields().iter().rev() {
                let field_name = field.name().to_string();
                field_names.insert(0, field_name);
            }
            parent = class.parent()?;
        }

        for field in self.declared_fields() {
            let field_name = field.name().to_string();
            field_names.push(field_name);
        }
        Ok(field_names)
    }

    /// Field offset by name.  This is primarily used by the Unsafe class that references fields by
    /// offset.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn field_offset<S: AsRef<str>>(&self, name: S) -> Result<usize> {
        let name = name.as_ref().to_string();
        let field_names = self.field_names()?;
        for (offset, field_name) in field_names.iter().enumerate().rev() {
            if field_name == &name {
                return Ok(offset);
            }
        }
        Err(FieldNotFound {
            class_name: self.name().to_string(),
            field_name: name,
        })
    }

    /// Returns the field name for an offset.  This is primarily used by the Unsafe class that
    /// references fields by offset.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn field_name(&self, offset: usize) -> Result<String> {
        let field_names = self.field_names()?;
        let Some(key) = field_names.get(offset) else {
            return Err(FieldNotFound {
                class_name: self.name().to_string(),
                field_name: offset.to_string(),
            });
        };

        Ok(key.clone())
    }

    /// Get the class initializer method.
    #[must_use]
    pub fn class_initializer(&self) -> Option<Arc<Method>> {
        self.method(CLASS_INITIALIZER_NAME, "()V")
    }

    /// Get an object initializer method.
    #[must_use]
    pub fn object_initializer(&self, descriptor: &str) -> Option<Arc<Method>> {
        self.method(CONSTRUCTOR_NAME, descriptor)
    }

    /// Returns `true` if this class declares at least one non-static, non-private `final` method.
    #[inline]
    pub(super) const fn has_final_instance_methods(&self) -> bool {
        self.has_final_instance_methods
    }

    /// Invoke `f` for each declared method without allocating an intermediate `Vec`.
    pub(super) fn try_for_each_method<E>(
        &self,
        mut f: impl FnMut(&Arc<Method>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            for entry in &payload.methods {
                f(&entry.0)?;
            }
            return Ok(());
        }
        for entry in &self.methods {
            f(&entry.0)?;
        }
        Ok(())
    }

    /// Get all methods.
    #[must_use]
    /// Returns the declared method at `index` in class-file declaration order without allocating
    /// a `Vec`, respecting active JVMTI class redefinitions.
    #[inline]
    pub fn method_at(&self, index: usize) -> Option<Arc<Method>> {
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            return payload.methods.get_index(index).map(|e| Arc::clone(&e.0));
        }
        self.methods.get_index(index).map(|e| Arc::clone(&e.0))
    }

    #[must_use]
    pub fn methods(&self) -> Vec<Arc<Method>> {
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            return payload
                .methods
                .iter()
                .map(|entry| Arc::clone(&entry.0))
                .collect();
        }
        self.methods
            .iter()
            .map(|entry| Arc::clone(&entry.0))
            .collect()
    }

    /// Returns the indices of declared methods whose compact [`crate::FastCode`] stream has
    /// already been built (used during `-Xshare:dump` to guide parallel CDS pre-warming).
    #[must_use]
    pub fn fast_code_method_indices(&self) -> Vec<u16> {
        let mut indices = Vec::new();
        for (idx, entry) in self.methods.iter().enumerate() {
            if entry.0.has_fast_code()
                && let Ok(idx_u16) = u16::try_from(idx)
            {
                indices.push(idx_u16);
            }
        }
        indices
    }

    /// Pre-builds compact [`crate::FastCode`] streams for the declared methods at `indices`
    /// (called off the mutator critical path by background CDS worker threads).
    pub fn warm_fast_code_methods(&self, indices: &[u16]) {
        for &idx in indices {
            if let Some(entry) = self.methods.get_index(usize::from(idx)) {
                let _ = entry.0.fast_code();
            }
        }
    }

    /// Get the classic public static main method declared by this class.
    /// Use [`Class::resolve_main_method`] for version-aware launch entry point selection.
    #[must_use]
    pub fn main_method(&self) -> Option<Arc<Method>> {
        let method = self.method("main", "([Ljava/lang/String;)V")?;
        if !method
            .access_flags()
            .contains(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC)
        {
            return None;
        }
        Some(method)
    }

    /// Get a method declared by this class by name and descriptor (without searching ancestors).
    #[must_use]
    pub fn method<N, D>(&self, name: N, descriptor: D) -> Option<Arc<Method>>
    where
        N: AsRef<str>,
        D: AsRef<str>,
    {
        let name = name.as_ref();
        let descriptor = descriptor.as_ref();
        let key = MethodLookup(name, descriptor);
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            if let Some(entry) = payload.methods.get(&key) {
                return Some(Arc::clone(&entry.0));
            }
            if let Some(polymorphic_descriptor) = POLYMORPHIC_METHODS.get(&(self.name(), name)) {
                if self.name() == "java/lang/invoke/VarHandle"
                    && let Some((_, result @ ("V" | "Z"))) = polymorphic_descriptor.rsplit_once(')')
                    && descriptor.rsplit_once(')').map(|(_, ty)| ty) != Some(result)
                {
                    return None;
                }
                let poly_key = MethodLookup(name, polymorphic_descriptor);
                if let Some(entry) = payload.methods.get(&poly_key) {
                    return Some(Arc::clone(&entry.0));
                }
            }
            return None;
        }
        if let Some(entry) = self.methods.get(&key) {
            return Some(Arc::clone(&entry.0));
        }

        // Use the cached class name instead of parsing from class_file
        if let Some(polymorphic_descriptor) = POLYMORPHIC_METHODS.get(&(self.name(), name)) {
            // A VarHandle method declared to return void or boolean keeps that
            // result type even though its parameter types are signature-polymorphic.
            if self.name() == "java/lang/invoke/VarHandle"
                && let Some((_, result @ ("V" | "Z"))) = polymorphic_descriptor.rsplit_once(')')
                && descriptor.rsplit_once(')').map(|(_, ty)| ty) != Some(result)
            {
                return None;
            }
            let poly_key = MethodLookup(name, polymorphic_descriptor);
            if let Some(entry) = self.methods.get(&poly_key) {
                return Some(Arc::clone(&entry.0));
            }
        }

        None
    }

    /// Get a method declared by this class by name and descriptor (without searching ancestors).
    ///
    /// # Errors
    ///
    /// if the method is not found.
    pub fn try_get_method<N, D>(&self, name: N, descriptor: D) -> Result<Arc<Method>>
    where
        N: AsRef<str>,
        D: AsRef<str>,
    {
        let name = name.as_ref();
        let descriptor = descriptor.as_ref();
        let Some(method) = self.method(name, descriptor) else {
            return Err(MethodNotFound {
                class_name: self.name().to_string(),
                method_name: name.to_string(),
                method_descriptor: descriptor.to_string(),
            });
        };
        Ok(method)
    }

    /// Get the object for the class.
    ///
    /// # Errors
    ///
    /// if the object cannot be accessed due to a poisoned lock.
    pub fn object(&self) -> Result<Option<Value>> {
        let entry = {
            let object_guard = self
                .object
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            object_guard.clone()
        };
        Ok(entry.and_then(|value| value.to_value()))
    }

    /// Lock-free cached `ObjectHeader` pointer for this class's `java.lang.Class` mirror, or null
    /// if the mirror has not been materialized yet.
    ///
    /// The returned pointer stays live as long as this `Class` keeps its rooted `Value` in
    /// `self.object`.
    #[inline]
    #[must_use]
    pub fn cached_object_header(&self) -> *mut ristretto_gc::ObjectHeader {
        self.mirror_header.load(Ordering::Acquire)
    }

    /// Set the object for the class.
    ///
    /// # Errors
    ///
    /// if the object cannot be set due to a poisoned lock.
    pub fn set_object(&self, object: Option<Value>) -> Result<()> {
        let collector = match &object {
            Some(Value::Object(Some(obj))) => obj.collector().upgrade(),
            _ => None,
        };
        let new_entry = object.map(|value| ClassHeapValue::from_value(self.unloadable, value));
        let new_header = new_entry
            .as_ref()
            .map_or(std::ptr::null_mut(), ClassHeapValue::raw_header);
        let old = {
            let mut object_guard = self
                .object
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            self.mirror_header.store(new_header, Ordering::Release);
            std::mem::replace(&mut *object_guard, new_entry)
        };
        let old_collector = old.as_ref().and_then(|entry| match entry.to_value() {
            Some(Value::Object(Some(obj))) => obj.collector().upgrade(),
            _ => None,
        });
        if let Some(old) = old {
            old.fire_overwrite_barrier();
        }
        if let Some(gc) = collector.or(old_collector) {
            self.sync_type_table_mirrors(&gc);
        }
        Ok(())
    }

    /// Set the object for the class only if it has not already been set.
    /// Returns the existing object if one was already cached, or the provided object if it was set.
    /// This prevents TOCTOU races in async contexts where multiple tasks may try to create
    /// and cache a class mirror concurrently.
    ///
    /// # Errors
    ///
    /// if the object cannot be set due to a poisoned lock.
    pub fn set_object_if_absent(&self, object: Value) -> Result<Value> {
        let collector = match &object {
            Value::Object(Some(obj)) => obj.collector().upgrade(),
            _ => None,
        };
        let mut candidate = Some(ClassHeapValue::from_value(self.unloadable, object.clone()));
        let new_header = candidate
            .as_ref()
            .map_or(std::ptr::null_mut(), ClassHeapValue::raw_header);
        loop {
            let existing = {
                let mut object_guard = self
                    .object
                    .write()
                    .map_err(|error| PoisonedLock(error.to_string()))?;
                match object_guard.as_ref() {
                    Some(existing)
                        if !matches!(
                            existing,
                            ClassHeapValue::Unrooted { weak, .. }
                                if weak.target_header_raw().is_null()
                        ) =>
                    {
                        Some(existing.clone())
                    }
                    _ => {
                        *object_guard = candidate.take();
                        self.mirror_header.store(new_header, Ordering::Release);
                        None
                    }
                }
            };
            let Some(existing) = existing else {
                if let Some(gc) = collector {
                    self.sync_type_table_mirrors(&gc);
                }
                return Ok(object);
            };
            if let Some(value) = existing.to_value() {
                return Ok(value);
            }
        }
    }

    /// Get the `ProtectionDomain` associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be accessed due to a poisoned lock.
    pub fn protection_domain(&self) -> Result<Option<Value>> {
        let entry = {
            let guard = self
                .protection_domain
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard.clone()
        };
        Ok(entry.and_then(|value| value.to_value()))
    }

    /// Set the `ProtectionDomain` associated with the class.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be set due to a poisoned lock.
    pub fn set_protection_domain(&self, protection_domain: Option<Value>) -> Result<()> {
        let new_entry =
            protection_domain.map(|value| ClassHeapValue::from_value(self.unloadable, value));
        let old = {
            let mut guard = self
                .protection_domain
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            std::mem::replace(&mut *guard, new_entry)
        };
        if let Some(old) = old {
            old.fire_overwrite_barrier();
        }
        Ok(())
    }

    /// Get the signers array (`Object[]`) associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the signers cannot be accessed due to a poisoned lock.
    pub fn signers(&self) -> Result<Option<Value>> {
        let entry = {
            let guard = self
                .signers
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard.clone()
        };
        Ok(entry.and_then(|value| value.to_value()))
    }

    /// Set the signers array (`Object[]`) associated with the class.
    ///
    /// # Errors
    ///
    /// if the signers cannot be set due to a poisoned lock.
    pub fn set_signers(&self, signers: Option<Value>) -> Result<()> {
        let new_entry = signers.map(|value| ClassHeapValue::from_value(self.unloadable, value));
        let old = {
            let mut guard = self
                .signers
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            std::mem::replace(&mut *guard, new_entry)
        };
        if let Some(old) = old {
            old.fire_overwrite_barrier();
        }
        Ok(())
    }

    /// Returns `true` if eager signed-JAR verification has completed for this class.
    #[must_use]
    pub fn is_signed_jar_verified(&self) -> bool {
        self.signed_jar_verified.load(Ordering::Acquire)
    }

    /// Marks this class as having completed eager signed-JAR verification.
    pub fn set_signed_jar_verified(&self) {
        self.signed_jar_verified.store(true, Ordering::Release);
    }

    /// Returns `true` if this class has live-object constant pool patches installed.
    #[inline]
    #[must_use]
    pub fn has_constant_pool_patches(&self) -> bool {
        self.has_constant_pool_patches.load(Ordering::Acquire)
    }

    /// Look up a live-object constant pool patch installed for `index`, if any.
    ///
    /// # Errors
    ///
    /// if the constant pool patches cannot be accessed due to a poisoned lock.
    pub fn constant_pool_patch(&self, index: u16) -> Result<Option<Value>> {
        if !self.has_constant_pool_patches.load(Ordering::Acquire) {
            return Ok(None);
        }
        let Some(lock) = self.constant_pool_patches.get() else {
            return Ok(None);
        };
        let entry = {
            let guard = lock
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard
                .as_ref()
                .and_then(|patches| patches.get(&index).cloned())
        };
        Ok(entry.and_then(|value| value.to_value()))
    }

    /// Install live-object constant pool patches for an anonymous class.
    ///
    /// # Errors
    ///
    /// if the constant pool patches cannot be stored due to a poisoned lock.
    pub fn set_constant_pool_patches(&self, patches: AHashMap<u16, Value>) -> Result<()> {
        let converted = if patches.is_empty() {
            None
        } else {
            Some(
                patches
                    .into_iter()
                    .map(|(k, v)| (k, ClassHeapValue::from_value(self.unloadable, v)))
                    .collect(),
            )
        };
        let has_patches = converted.is_some();
        if !has_patches && self.constant_pool_patches.get().is_none() {
            self.has_constant_pool_patches
                .store(false, Ordering::Release);
            return Ok(());
        }
        let lock = self
            .constant_pool_patches
            .get_or_init(|| Box::new(std::sync::RwLock::new(None)));
        let old = {
            let mut guard = lock
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            self.has_constant_pool_patches
                .store(has_patches, Ordering::Release);
            std::mem::replace(&mut *guard, converted)
        };
        if let Some(old_map) = old {
            for value in old_map.into_values() {
                value.fire_overwrite_barrier();
            }
        }
        Ok(())
    }

    /// Determine if this class is a subclass of the given class.
    ///
    /// # Errors
    ///
    /// if the parent class cannot be accessed due to a poisoned lock.
    pub fn is_subclass_of(&self, class: &Self) -> Result<bool> {
        let mut current: Option<Arc<Self>> = self.parent()?;
        while let Some(parent) = current {
            if std::ptr::eq(parent.as_ref(), class) {
                return Ok(true);
            }
            current = parent.parent()?;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GcObject;
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        Method as ClassFileMethod, MethodAccessFlags,
    };
    use ristretto_gc::GarbageCollector;

    #[test]
    #[expect(clippy::too_many_lines)]
    fn test_members_redefined_varhandle_volatile_statics_and_cp_patches() -> Result<()> {
        let gc = GarbageCollector::new();
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class("java/lang/invoke/VarHandle")?;
        let fname = cp.add_utf8("v")?;
        let fdesc = cp.add_utf8("I")?;
        let set_name = cp.add_utf8("set")?;
        let set_desc = cp.add_utf8("([Ljava/lang/Object;)V")?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: cp,
            this_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::VOLATILE,
                name_index: fname,
                descriptor_index: fdesc,
                field_type: FieldType::parse("I")?,
                attributes: Vec::new(),
            }],
            methods: vec![ClassFileMethod {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
                name_index: set_name,
                descriptor_index: set_desc,
                attributes: Vec::new(),
            }],
            ..Default::default()
        };
        let cls = Class::from(None, cf.clone())?;

        // Field / static lookup error paths & volatile static access.
        assert!(cls.static_storage(99).is_err());
        assert!(cls.static_value(99).is_err());
        assert!(cls.set_static_value(99, Value::Int(1)).is_err());
        assert!(cls.static_value("missing").is_err());
        cls.set_static_value("v", Value::Int(55))?;
        assert_eq!(cls.static_value("v")?, Value::Int(55));

        // Signature-polymorphic VarHandle lookup: wrong return type returns None, void returns Some.
        assert!(cls.method("set", "(I)I").is_none());
        assert!(cls.method("set", "(I)V").is_some());

        // Apply redefinition and exercise redefined payload paths for try_for_each_method, method_at, and VarHandle lookup.
        assert_eq!(cls.apply_redefinition(cf, None)?, 1);
        let mut count = 0usize;
        cls.try_for_each_method(|_| -> Result<()> {
            count += 1;
            Ok(())
        })?;
        assert_eq!(count, 1);
        assert!(cls.method_at(0).is_some());
        assert!(cls.method("set", "(I)I").is_none());
        assert!(cls.method("set", "(I)V").is_some());

        // Constant pool patches: empty when None, install patches, overwrite fires barrier, clear.
        assert_eq!(cls.constant_pool_patch(1)?, None);
        cls.set_constant_pool_patches(AHashMap::default())?;
        let obj1 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            2,
        )?));
        let obj2 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            2,
        )?));
        let mut p1 = AHashMap::default();
        p1.insert(1, obj1.clone());
        cls.set_constant_pool_patches(p1)?;
        assert!(cls.constant_pool_patch(1)?.is_some());
        let mut p2 = AHashMap::default();
        p2.insert(1, obj2.clone());
        cls.set_constant_pool_patches(p2)?;
        cls.set_constant_pool_patches(AHashMap::default())?;

        // set_object_if_absent & set_object overwrite barrier.
        let installed = cls.set_object_if_absent(obj1.clone())?;
        assert!(installed.is_object());
        let existing = cls.set_object_if_absent(obj2.clone())?;
        assert!(existing.is_object());
        cls.set_object(Some(obj2))?;
        cls.set_protection_domain(Some(obj1.clone()))?;
        cls.set_protection_domain(None)?;
        cls.set_signers(Some(obj1))?;
        cls.set_signers(None)?;

        // Declared static accessors (present & missing), inherited static lookup from parent,
        // and set_static_value_unchecked.
        assert_eq!(cls.declared_static_value("v")?, Value::Int(55));
        assert!(cls.declared_static_value("missing").is_err());
        cls.set_declared_static_value("v", Value::Int(77))?;
        assert!(
            cls.set_declared_static_value("missing", Value::Int(1))
                .is_err()
        );
        cls.set_static_value_unchecked("v", Value::Int(88))?;
        assert_eq!(cls.static_value("v")?, Value::Int(88));
        assert!(!cls.has_final_instance_fields());

        let mut sub_cp = ConstantPool::new();
        let sub_this = sub_cp.add_class("SubMembers")?;
        let sub_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: sub_cp,
                this_class: sub_this,
                ..Default::default()
            },
        )?;
        sub_cls.set_parent(Some(cls))?;
        assert_eq!(sub_cls.static_field("v")?.name(), "v");
        assert!(sub_cls.static_field("missing").is_err());
        assert_eq!(sub_cls.static_value("v")?, Value::Int(88));
        assert!(sub_cls.static_value("missing").is_err());
        Ok(())
    }
}
