//! Thread-safe 64-bit JDWP ID registry mapping classes, methods, fields, objects, and stack frames
//! to canonical 64-bit wire identifiers.

use super::protocol::{JdwpLocation, tag, type_tag};
use dashmap::DashMap;
use portable_atomic::AtomicU64;
use ristretto_classloader::{Class, Method, Value};
use ristretto_gc::ObjectId;
use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Stored strong-rooted entry for an exported JDWP `ObjectID`.
#[derive(Clone, Debug)]
struct ObjectEntry {
    value: Value,
    ref_count: u32,
    collection_disabled: bool,
}

/// Stored metadata for an exported JDWP `MethodID`.
#[derive(Clone, Debug)]
pub(crate) struct MethodRef {
    /// `ReferenceTypeID` of the declaring class.
    pub(crate) class_id: u64,
    /// Declaring class.
    pub(crate) class: Arc<Class>,
    /// Method name.
    pub(crate) name: String,
    /// Method descriptor.
    pub(crate) descriptor: String,
}

impl MethodRef {
    /// Resolves the current [`Arc<Method>`] (EMCP-safe across `RedefineClasses`).
    #[must_use]
    pub(crate) fn resolve(&self) -> Option<Arc<Method>> {
        self.class.method(&self.name, &self.descriptor)
    }
}

/// Stored metadata for an exported JDWP `FieldID`.
#[derive(Clone, Debug)]
pub(crate) struct FieldRef {
    /// `ReferenceTypeID` of the declaring class.
    pub(crate) class_id: u64,
    /// Declaring class.
    pub(crate) class: Arc<Class>,
    /// Declared field name.
    pub(crate) name: String,
}

/// Stored metadata for an exported JDWP `FrameID`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FrameRef {
    /// Internal thread ID.
    pub(crate) thread_id: u64,
    /// Frame depth (0 = top of stack).
    pub(crate) depth: usize,
    /// Thread frame-generation counter captured when this ID was issued.
    pub(crate) generation: u64,
}

/// Thread-safe canonical registry for all 64-bit JDWP identifiers.
pub(crate) struct IdRegistry {
    next_id: AtomicU64,
    // ReferenceTypeID <-> Arc<Class> (canonicalized by Arc::as_ptr)
    class_to_id: DashMap<usize, u64>,
    id_to_class: DashMap<u64, Arc<Class>>,
    // MethodID <-> (ref_type_id, name, descriptor)
    method_key_to_id: DashMap<(u64, String, String), u64>,
    id_to_method: DashMap<u64, MethodRef>,
    // FieldID <-> (ref_type_id, field_name)
    field_key_to_id: DashMap<(u64, String), u64>,
    id_to_field: DashMap<u64, FieldRef>,
    // ObjectID <-> Value (canonicalized by GC ObjectId)
    obj_identity_to_id: DashMap<ObjectId, u64>,
    id_to_object: DashMap<u64, ObjectEntry>,
    // Track mapping from Thread ObjectID -> internal thread_id
    object_id_to_thread_id: DashMap<u64, u64>,
    thread_id_to_object_id: DashMap<u64, u64>,
    // FrameID <-> (thread_id, depth, generation)
    frame_key_to_id: DashMap<FrameRef, u64>,
    id_to_frame: DashMap<u64, FrameRef>,
}

impl Default for IdRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for IdRegistry {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdRegistry")
            .field("classes", &self.id_to_class.len())
            .field("methods", &self.id_to_method.len())
            .field("fields", &self.id_to_field.len())
            .field("objects", &self.id_to_object.len())
            .field("frames", &self.id_to_frame.len())
            .finish_non_exhaustive()
    }
}

impl IdRegistry {
    /// Creates an empty `IdRegistry` starting IDs at 1 (`0` is reserved for null).
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            class_to_id: DashMap::new(),
            id_to_class: DashMap::new(),
            method_key_to_id: DashMap::new(),
            id_to_method: DashMap::new(),
            field_key_to_id: DashMap::new(),
            id_to_field: DashMap::new(),
            obj_identity_to_id: DashMap::new(),
            id_to_object: DashMap::new(),
            object_id_to_thread_id: DashMap::new(),
            thread_id_to_object_id: DashMap::new(),
            frame_key_to_id: DashMap::new(),
            id_to_frame: DashMap::new(),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Returns the canonical `ReferenceTypeID` for `class`, allocating one if new.
    pub(crate) fn reference_type_id(&self, class: &Arc<Class>) -> u64 {
        let ptr = Arc::as_ptr(class) as usize;
        if let Some(existing) = self.class_to_id.get(&ptr) {
            return *existing.value();
        }
        let id = self.alloc_id();
        let entry = self.class_to_id.entry(ptr).or_insert(id);
        let final_id = *entry.value();
        if final_id == id {
            self.id_to_class.insert(final_id, class.clone());
        }
        final_id
    }

    /// Looks up a class by `ReferenceTypeID`.
    #[must_use]
    pub(crate) fn get_class(&self, ref_type_id: u64) -> Option<Arc<Class>> {
        self.id_to_class
            .get(&ref_type_id)
            .map(|entry| entry.value().clone())
    }

    /// Returns the canonical JDWP `TypeTag` for `class`.
    #[must_use]
    pub(crate) fn type_tag_for(class: &Class) -> u8 {
        if class.is_array() {
            type_tag::ARRAY
        } else if class.is_interface() {
            type_tag::INTERFACE
        } else {
            type_tag::CLASS
        }
    }

    /// Returns the canonical `MethodID` for `(class, method)`.
    pub(crate) fn method_id(&self, class: &Arc<Class>, method: &Method) -> u64 {
        let class_id = self.reference_type_id(class);
        let key = (
            class_id,
            method.name().to_owned(),
            method.descriptor().to_owned(),
        );
        if let Some(existing) = self.method_key_to_id.get(&key) {
            return *existing.value();
        }
        let id = self.alloc_id();
        let entry = self.method_key_to_id.entry(key).or_insert(id);
        let final_id = *entry.value();
        if final_id == id {
            self.id_to_method.insert(
                final_id,
                MethodRef {
                    class_id,
                    class: class.clone(),
                    name: method.name().to_owned(),
                    descriptor: method.descriptor().to_owned(),
                },
            );
        }
        final_id
    }

    /// Looks up a method reference by `MethodID`.
    #[must_use]
    pub(crate) fn get_method(&self, method_id: u64) -> Option<MethodRef> {
        self.id_to_method
            .get(&method_id)
            .map(|entry| entry.value().clone())
    }

    /// Returns the canonical `FieldID` for `(class, field_name)`.
    pub(crate) fn field_id(&self, class: &Arc<Class>, field_name: &str) -> u64 {
        let class_id = self.reference_type_id(class);
        let key = (class_id, field_name.to_owned());
        if let Some(existing) = self.field_key_to_id.get(&key) {
            return *existing.value();
        }
        let id = self.alloc_id();
        let entry = self.field_key_to_id.entry(key).or_insert(id);
        let final_id = *entry.value();
        if final_id == id {
            self.id_to_field.insert(
                final_id,
                FieldRef {
                    class_id,
                    class: class.clone(),
                    name: field_name.to_owned(),
                },
            );
        }
        final_id
    }

    /// Looks up a field reference by `FieldID`.
    #[must_use]
    pub(crate) fn get_field(&self, field_id: u64) -> Option<FieldRef> {
        self.id_to_field
            .get(&field_id)
            .map(|entry| entry.value().clone())
    }

    /// Builds a [`JdwpLocation`] for `(class, method, bci)`.
    pub(crate) fn location(&self, class: &Arc<Class>, method: &Method, bci: usize) -> JdwpLocation {
        JdwpLocation {
            type_tag: Self::type_tag_for(class),
            class_id: self.reference_type_id(class),
            method_id: self.method_id(class, method),
            index: bci as u64,
        }
    }

    /// Returns the canonical `ObjectID` for a Java reference `Value` (`0` for null), incrementing
    /// its debugger reference count.
    pub(crate) fn object_id(&self, value: &Value) -> u64 {
        let Value::Object(Some(gc_obj)) = value else {
            return 0;
        };
        let identity = gc_obj.identity();
        if let Some(existing) = self.obj_identity_to_id.get(&identity) {
            let id = *existing.value();
            if let Some(mut entry) = self.id_to_object.get_mut(&id) {
                entry.ref_count = entry.ref_count.saturating_add(1);
            }
            return id;
        }
        let id = self.alloc_id();
        let entry = self.obj_identity_to_id.entry(identity).or_insert(id);
        let final_id = *entry.value();
        if final_id == id {
            self.id_to_object.insert(
                final_id,
                ObjectEntry {
                    value: value.clone(),
                    ref_count: 1,
                    collection_disabled: false,
                },
            );
        } else if let Some(mut existing) = self.id_to_object.get_mut(&final_id) {
            existing.ref_count = existing.ref_count.saturating_add(1);
        }
        final_id
    }

    /// Returns the canonical `ObjectID` for a live thread and records the `ObjectID <-> thread_id`
    /// association.
    pub(crate) fn thread_object_id(&self, thread_id: u64, thread_object: &Value) -> u64 {
        let obj_id = self.object_id(thread_object);
        if obj_id != 0 {
            self.object_id_to_thread_id.insert(obj_id, thread_id);
            self.thread_id_to_object_id.insert(thread_id, obj_id);
        }
        obj_id
    }

    /// Resolves a JDWP `threadID` (`ObjectID`) to its internal VM `thread_id`.
    #[must_use]
    pub(crate) fn thread_id_for_object_id(&self, object_id: u64) -> Option<u64> {
        if let Some(tid) = self.object_id_to_thread_id.get(&object_id) {
            return Some(*tid.value());
        }
        let value = self.get_object(object_id)?;
        let eetop = value
            .as_object_ref()
            .ok()?
            .value("eetop")
            .ok()?
            .as_i64()
            .ok()?;
        u64::try_from(eetop).ok().filter(|&id| id > 0)
    }

    /// Looks up the previously exported `ObjectID` for an internal `thread_id`.
    #[must_use]
    pub(crate) fn object_id_for_thread_id(&self, thread_id: u64) -> Option<u64> {
        self.thread_id_to_object_id
            .get(&thread_id)
            .map(|entry| *entry.value())
    }

    /// Looks up a Java `Value` by `ObjectID`.
    #[must_use]
    pub(crate) fn get_object(&self, object_id: u64) -> Option<Value> {
        if object_id == 0 {
            return Some(Value::Object(None));
        }
        self.id_to_object
            .get(&object_id)
            .map(|entry| entry.value().value.clone())
    }

    /// Marks an object as non-collectible (`ObjectReference.DisableCollection`).
    pub(crate) fn disable_collection(&self, object_id: u64) -> bool {
        if let Some(mut entry) = self.id_to_object.get_mut(&object_id) {
            entry.collection_disabled = true;
            true
        } else {
            false
        }
    }

    /// Allows an object to be collected again (`ObjectReference.EnableCollection`).
    pub(crate) fn enable_collection(&self, object_id: u64) -> bool {
        if let Some(mut entry) = self.id_to_object.get_mut(&object_id) {
            entry.collection_disabled = false;
            true
        } else {
            false
        }
    }

    /// Decrements an object's JDWP refcount (`VirtualMachine.DisposeObjects`).
    pub(crate) fn dispose_object(&self, object_id: u64, ref_count: u32) {
        if self.object_id_to_thread_id.contains_key(&object_id) {
            return;
        }
        let mut should_remove = false;
        if let Some(mut entry) = self.id_to_object.get_mut(&object_id) {
            entry.ref_count = entry.ref_count.saturating_sub(ref_count);
            if entry.ref_count == 0 && !entry.collection_disabled {
                should_remove = true;
            }
        }
        if should_remove
            && let Some((_, removed)) = self.id_to_object.remove(&object_id)
            && let Value::Object(Some(gc_obj)) = removed.value
        {
            self.obj_identity_to_id.remove(&gc_obj.identity());
        }
    }

    /// Computes the exact JDWP runtime value tag (`s`, `t`, `g`, `l`, `c`, `[`, or `L`) for a Java
    /// object reference.
    #[must_use]
    pub(crate) fn tag_for_object(value: &Value) -> u8 {
        let Value::Object(Some(gc_obj)) = value else {
            return tag::OBJECT;
        };
        if gc_obj.array_len().is_some() {
            return tag::ARRAY;
        }
        let Ok(class) = gc_obj.object_class() else {
            return tag::OBJECT;
        };
        if class.is_array() {
            return tag::ARRAY;
        }
        let name = class.name();
        if name == "java/lang/String" {
            return tag::STRING;
        }
        if name == "java/lang/Class" {
            return tag::CLASS_OBJECT;
        }
        // Walk superclass chain to detect Thread, ThreadGroup, and ClassLoader subclasses.
        let mut cur = Some(class);
        while let Some(cls) = cur {
            match cls.name() {
                "java/lang/Thread" => return tag::THREAD,
                "java/lang/ThreadGroup" => return tag::THREAD_GROUP,
                "java/lang/ClassLoader" => return tag::CLASS_LOADER,
                _ => {}
            }
            cur = cls.parent().ok().flatten();
        }
        tag::OBJECT
    }

    /// Returns a canonical `FrameID` for `(thread_id, depth, generation)`.
    pub(crate) fn frame_id(&self, thread_id: u64, depth: usize, generation: u64) -> u64 {
        let key = FrameRef {
            thread_id,
            depth,
            generation,
        };
        if let Some(existing) = self.frame_key_to_id.get(&key) {
            return *existing.value();
        }
        let id = self.alloc_id();
        let entry = self.frame_key_to_id.entry(key).or_insert(id);
        let final_id = *entry.value();
        if final_id == id {
            self.id_to_frame.insert(final_id, key);
        }
        final_id
    }

    /// Resolves a `FrameID` back to its [`FrameRef`].
    #[must_use]
    pub(crate) fn get_frame(&self, frame_id: u64) -> Option<FrameRef> {
        self.id_to_frame.get(&frame_id).map(|entry| *entry.value())
    }

    /// Releases all GC-rooted objects and cached IDs (called on disconnect/teardown).
    pub(crate) fn clear(&self) {
        self.id_to_object.clear();
        self.obj_identity_to_id.clear();
        self.object_id_to_thread_id.clear();
        self.thread_id_to_object_id.clear();
        self.frame_key_to_id.clear();
        self.id_to_frame.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, JavaObject, VM};
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn id_registry_tags_disposal_frames_and_eetop_lookup() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let thread = vm.primordial_thread().await?;
        let ids = IdRegistry::default();

        let str_cls = thread.class("java/lang/String").await?;
        let runnable_cls = thread.class("java/lang/Runnable").await?;
        let arr_cls = thread.class("[I").await?;
        assert_eq!(IdRegistry::type_tag_for(&str_cls), type_tag::CLASS);
        assert_eq!(IdRegistry::type_tag_for(&runnable_cls), type_tag::INTERFACE);
        assert_eq!(IdRegistry::type_tag_for(&arr_cls), type_tag::ARRAY);

        let str_cid = ids.reference_type_id(&str_cls);
        assert_eq!(ids.reference_type_id(&str_cls), str_cid);
        assert!(ids.get_class(str_cid).is_some());

        let len_m = str_cls.try_get_method("length", "()I")?;
        let mid = ids.method_id(&str_cls, &len_m);
        assert_eq!(ids.method_id(&str_cls, &len_m), mid);
        assert!(ids.get_method(mid).is_some());

        let fid = ids.field_id(&str_cls, "value");
        assert_eq!(ids.field_id(&str_cls, "value"), fid);
        assert!(ids.get_field(fid).is_some());
        let loc = ids.location(&str_cls, &len_m, 4);
        assert_eq!(loc.index, 4);

        // Null object lookup and tags across all object categories.
        assert_eq!(ids.object_id(&Value::Object(None)), 0);
        assert!(ids.get_object(0).is_some_and(|v| v.is_null()));
        assert_eq!(
            IdRegistry::tag_for_object(&Value::Object(None)),
            tag::OBJECT
        );

        let arr_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32]));
        assert_eq!(IdRegistry::tag_for_object(&arr_val), tag::ARRAY);
        let str_val = "abc".to_object(&thread).await?;
        assert_eq!(IdRegistry::tag_for_object(&str_val), tag::STRING);
        let mirror_val = str_cls.to_object(&thread).await?;
        assert_eq!(IdRegistry::tag_for_object(&mirror_val), tag::CLASS_OBJECT);
        let thread_obj = thread.java_object().await;
        assert_eq!(IdRegistry::tag_for_object(&thread_obj), tag::THREAD);
        let tg_val = thread
            .object(
                "java/lang/ThreadGroup",
                "Ljava/lang/String;",
                std::slice::from_ref(&str_val),
            )
            .await?;
        assert_eq!(IdRegistry::tag_for_object(&tg_val), tag::THREAD_GROUP);
        let obj_val = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert_eq!(IdRegistry::tag_for_object(&obj_val), tag::OBJECT);

        // `thread_id_for_object_id` fallback reads `eetop` before explicit thread_object_id mapping.
        let unmapped_tid_oid = ids.object_id(&thread_obj);
        assert_eq!(
            ids.thread_id_for_object_id(unmapped_tid_oid),
            Some(thread.id())
        );
        assert_eq!(
            ids.thread_object_id(thread.id(), &thread_obj),
            unmapped_tid_oid
        );
        // Thread objects are protected from `dispose_object`.
        ids.dispose_object(unmapped_tid_oid, 99);
        assert!(ids.get_object(unmapped_tid_oid).is_some());

        // Refcount, disable/enable collection, and disposal on normal object + missing id.
        let oid = ids.object_id(&obj_val);
        assert_eq!(ids.object_id(&obj_val), oid);
        assert!(!ids.disable_collection(999_999));
        assert!(!ids.enable_collection(999_999));
        assert!(ids.disable_collection(oid));
        ids.dispose_object(oid, 2);
        assert!(ids.get_object(oid).is_some());
        assert!(ids.enable_collection(oid));
        ids.dispose_object(oid, 1);
        assert!(ids.get_object(oid).is_none());

        // Frame IDs + clear.
        let fr_id = ids.frame_id(1, 0, 1);
        assert_eq!(ids.frame_id(1, 0, 1), fr_id);
        assert!(ids.get_frame(fr_id).is_some());
        ids.clear();
        assert!(ids.get_frame(fr_id).is_none());
        Ok(())
    }
}
