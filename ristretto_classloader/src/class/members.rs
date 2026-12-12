//! Field, method, mirror object, constant-pool patch, and hierarchy accessors for `Class`.

use super::{Class, POLYMORPHIC_METHODS, StaticFieldStorage};
use crate::Error::{FieldNotFound, MethodNotFound, PoisonedLock};
use crate::field::FieldKey;
use crate::{ClassValueSlot, Field, Method, Result, Value};
use ahash::AHashMap;
use ristretto_classfile::{CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, MethodAccessFlags};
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
        if let Ok((_field, value_lock)) = self.static_field_value(key) {
            let value_guard = value_lock
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            return Ok(value_guard.clone());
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

    /// Set a static field value.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn set_static_value<K: FieldKey>(&self, key: K, value: Value) -> Result<()> {
        let (field, value_lock) = self.static_field_value(key)?;
        let value = field.checked_value(value)?;
        let mut value_guard = value_lock
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *value_guard = value;
        Ok(())
    }

    /// Set a static field value without checking field constraints.
    ///
    /// # Errors
    ///
    /// if the field is not found.
    pub fn set_static_value_unchecked<K: FieldKey>(&self, key: K, value: Value) -> Result<()> {
        let (_field, value_lock) = self.static_field_value(key)?;
        let mut value_guard = value_lock
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *value_guard = value;
        Ok(())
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

    /// Get all methods.
    #[must_use]
    pub fn methods(&self) -> Vec<Arc<Method>> {
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            return payload.methods.values().cloned().collect();
        }
        self.methods.values().cloned().collect()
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
        let signature = [name, descriptor].concat();
        if self.redefinition_version.load(Ordering::Acquire) != 0
            && let Some(payload) = self.redefined_payload.read().as_ref()
        {
            if let Some(method) = payload.methods.get(&signature) {
                return Some(method.clone());
            }
            if let Some(polymorphic_descriptor) = POLYMORPHIC_METHODS.get(&(self.name(), name)) {
                if self.name() == "java/lang/invoke/VarHandle"
                    && let Some((_, result @ ("V" | "Z"))) = polymorphic_descriptor.rsplit_once(')')
                    && descriptor.rsplit_once(')').map(|(_, ty)| ty) != Some(result)
                {
                    return None;
                }
                let poly_sig = [name, polymorphic_descriptor].concat();
                if let Some(method) = payload.methods.get(&poly_sig) {
                    return Some(method.clone());
                }
            }
            return None;
        }
        if let Some(method) = self.methods.get(&signature) {
            return Some(method.clone());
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
            let signature = [name, polymorphic_descriptor].concat();
            if let Some(method) = self.methods.get(&signature) {
                return Some(method.clone());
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
        let slot = {
            let object_guard = self
                .object
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            object_guard.clone()
        };
        Ok(slot.and_then(|s| s.to_value()))
    }

    /// Lock-free cached `ObjectHeader` pointer for this class's `java.lang.Class` mirror, or null
    /// if the mirror has not been materialized yet.
    ///
    /// The returned pointer stays live as long as this `Class` keeps its rooted `Value` in
    /// `self.object`.
    #[inline]
    #[must_use]
    pub fn cached_object_header(&self) -> *mut ristretto_gc::ObjectHeader {
        self.cached_object_header.load(Ordering::Acquire) as *mut ristretto_gc::ObjectHeader
    }

    /// Set the object for the class.
    ///
    /// # Errors
    ///
    /// if the object cannot be set due to a poisoned lock.
    pub fn set_object(&self, object: Option<Value>) -> Result<()> {
        let header_addr = match &object {
            Some(Value::Object(Some(obj))) => obj.header_ptr() as usize,
            _ => 0,
        };
        let slot = object.map(|value| ClassValueSlot::from_value(value, self.unloadable));
        let old = {
            let mut object_guard = self
                .object
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            let old = std::mem::replace(&mut *object_guard, slot);
            self.cached_object_header
                .store(header_addr, Ordering::Release);
            old
        };
        if let Some(old) = old {
            old.shade_for_satb();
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
        let header_addr = match &object {
            Value::Object(Some(obj)) => obj.header_ptr() as usize,
            _ => 0,
        };
        loop {
            let existing_weak = {
                let mut object_guard = self
                    .object
                    .write()
                    .map_err(|error| PoisonedLock(error.to_string()))?;
                match object_guard.as_ref() {
                    Some(ClassValueSlot::Strong(existing)) => return Ok(existing.clone()),
                    Some(ClassValueSlot::Weak(weak)) => {
                        if weak.is_cleared() {
                            *object_guard =
                                Some(ClassValueSlot::from_value(object.clone(), self.unloadable));
                            self.cached_object_header
                                .store(header_addr, Ordering::Release);
                            return Ok(object);
                        }
                        weak.clone()
                    }
                    None => {
                        *object_guard =
                            Some(ClassValueSlot::from_value(object.clone(), self.unloadable));
                        self.cached_object_header
                            .store(header_addr, Ordering::Release);
                        return Ok(object);
                    }
                }
            };
            if let Some(upgraded) = existing_weak.upgrade() {
                return Ok(Value::Object(Some(upgraded)));
            }
        }
    }

    /// Get the `ProtectionDomain` associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be accessed due to a poisoned lock.
    pub fn protection_domain(&self) -> Result<Option<Value>> {
        let slot = {
            let guard = self
                .protection_domain
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard.clone()
        };
        Ok(slot.and_then(|s| s.to_value()))
    }

    /// Set the `ProtectionDomain` associated with the class.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be set due to a poisoned lock.
    pub fn set_protection_domain(&self, protection_domain: Option<Value>) -> Result<()> {
        let slot =
            protection_domain.map(|value| ClassValueSlot::from_value(value, self.unloadable));
        let old = {
            let mut guard = self
                .protection_domain
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            std::mem::replace(&mut *guard, slot)
        };
        if let Some(old) = old {
            old.shade_for_satb();
        }
        Ok(())
    }

    /// Get the signers array (`Object[]`) associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the signers cannot be accessed due to a poisoned lock.
    pub fn signers(&self) -> Result<Option<Value>> {
        let slot = {
            let guard = self
                .signers
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard.clone()
        };
        Ok(slot.and_then(|s| s.to_value()))
    }

    /// Set the signers array (`Object[]`) associated with the class.
    ///
    /// # Errors
    ///
    /// if the signers cannot be set due to a poisoned lock.
    pub fn set_signers(&self, signers: Option<Value>) -> Result<()> {
        let slot = signers.map(|value| ClassValueSlot::from_value(value, self.unloadable));
        let old = {
            let mut guard = self
                .signers
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            std::mem::replace(&mut *guard, slot)
        };
        if let Some(old) = old {
            old.shade_for_satb();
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

    /// Look up a live-object constant pool patch installed for `index`, if any.
    ///
    /// # Errors
    ///
    /// if the constant pool patches cannot be accessed due to a poisoned lock.
    pub fn constant_pool_patch(&self, index: u16) -> Result<Option<Value>> {
        if !self.has_constant_pool_patches.load(Ordering::Acquire) {
            return Ok(None);
        }
        let slot = {
            let guard = self
                .constant_pool_patches
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            guard
                .as_ref()
                .and_then(|patches| patches.get(&index).cloned())
        };
        Ok(slot.and_then(|s| s.to_value()))
    }

    /// Install live-object constant pool patches for an anonymous class.
    ///
    /// # Errors
    ///
    /// if the constant pool patches cannot be stored due to a poisoned lock.
    pub fn set_constant_pool_patches(&self, patches: AHashMap<u16, Value>) -> Result<()> {
        let slots = if patches.is_empty() {
            None
        } else {
            Some(
                patches
                    .into_iter()
                    .map(|(k, v)| (k, ClassValueSlot::from_value(v, self.unloadable)))
                    .collect(),
            )
        };
        let old = {
            let mut guard = self
                .constant_pool_patches
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            self.has_constant_pool_patches
                .store(slots.is_some(), Ordering::Release);
            std::mem::replace(&mut *guard, slots)
        };
        if let Some(old_patches) = old {
            for slot in old_patches.values() {
                slot.shade_for_satb();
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
    use crate::{ClassLoader, ClassPath, GcObject};
    use ristretto_classfile::{BaseType, ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_gc::GarbageCollector;

    #[test]
    fn test_unloadable_class_slots_overwrite_and_if_absent() -> Result<()> {
        let gc = GarbageCollector::new();
        let custom = ClassLoader::new_custom("custom_members", ClassPath::new(Vec::new()));
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("UnloadMembers")?;
        let cls = Class::from(
            Some(Arc::downgrade(&custom)),
            ClassFile {
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class,
                ..Default::default()
            },
        )?;

        let v1 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let v2 = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));

        // `set_object_if_absent` inserts weak slot, then returns existing live weak slot.
        let first = cls.set_object_if_absent(v1.clone())?;
        assert_eq!(first, v1);
        let second = cls.set_object_if_absent(v2.clone())?;
        assert_eq!(second, v1);
        assert_eq!(cls.object()?, Some(v1.clone()));
        // Overwriting invokes `old.shade_for_satb()`.
        cls.set_object(Some(v2.clone()))?;
        assert_eq!(cls.object()?, Some(v2.clone()));

        // Protection domain, signers, and constant pool patches (insert, overwrite, clear).
        cls.set_protection_domain(Some(v1.clone()))?;
        assert_eq!(cls.protection_domain()?, Some(v1.clone()));
        cls.set_protection_domain(Some(v2.clone()))?;
        assert_eq!(cls.protection_domain()?, Some(v2.clone()));

        cls.set_signers(Some(v1.clone()))?;
        assert_eq!(cls.signers()?, Some(v1.clone()));
        cls.set_signers(Some(v2.clone()))?;
        assert_eq!(cls.signers()?, Some(v2.clone()));

        let mut patches1 = AHashMap::default();
        patches1.insert(1, v1.clone());
        cls.set_constant_pool_patches(patches1)?;
        assert_eq!(cls.constant_pool_patch(1)?, Some(v1));
        let mut patches2 = AHashMap::default();
        patches2.insert(1, v2.clone());
        cls.set_constant_pool_patches(patches2)?;
        assert_eq!(cls.constant_pool_patch(1)?, Some(v2));
        cls.set_constant_pool_patches(AHashMap::default())?;
        assert_eq!(cls.constant_pool_patch(1)?, None);
        Ok(())
    }
}
