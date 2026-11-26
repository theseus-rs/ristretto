//! Resolved field storage shared by frames through per-class constant-pool tables.

use crate::Error::{InternalError, PoisonedLock};
use crate::JavaError::{IllegalAccessError, IncompatibleClassChangeError, NoSuchFieldError};
use crate::Result;
use crate::frame::Frame;
use crate::instruction::method_resolver::check_jpms_class_access;
use crate::reference_cache::ReferenceCache;
use dashmap::DashMap;
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, FieldAccessFlags, FieldType, JAVA_9,
};
use ristretto_classloader::{Class, Field, Object, Reference, ReferenceWriteGuardExt, Value};
use ristretto_gc::sync::RwLockWriteGuard;
use std::sync::{Arc, OnceLock, RwLock};

pub(crate) type FieldRefEntry = OnceLock<Arc<ResolvedFieldRef>>;
pub(crate) type FieldRefCache = ReferenceCache<FieldRefEntry>;

#[derive(Debug)]
enum FieldStorage {
    Instance(usize),
    Static(Arc<RwLock<Value>>),
}

/// The common receiver needs only a pointer comparison. Additional receiver classes are
/// checked once and retained so class-loader identity cannot be confused by address reuse.
#[derive(Debug, Default)]
struct ReceiverChecks {
    first: OnceLock<Arc<Class>>,
    others: OnceLock<DashMap<usize, Arc<Class>>>,
}

impl ReceiverChecks {
    fn contains(&self, class: &Arc<Class>) -> bool {
        self.first
            .get()
            .is_some_and(|first| Arc::ptr_eq(first, class))
            || self
                .others
                .get()
                .is_some_and(|others| others.contains_key(&(Arc::as_ptr(class) as usize)))
    }

    fn insert(&self, class: &Arc<Class>) {
        let first = self.first.get_or_init(|| class.clone());
        if !Arc::ptr_eq(first, class) {
            self.others
                .get_or_init(DashMap::new)
                .entry(Arc::as_ptr(class) as usize)
                .or_insert_with(|| class.clone());
        }
    }
}

#[derive(Debug)]
pub(crate) struct ResolvedFieldRef {
    pub(crate) declaring_class: Arc<Class>,
    field: Arc<Field>,
    storage: FieldStorage,
    /// Cross-package protected access also constrains the receiver at execution time.
    protected_receiver: Option<Arc<Class>>,
    receivers: ReceiverChecks,
}

impl ResolvedFieldRef {
    pub(crate) fn field_type(&self) -> &FieldType {
        self.field.field_type()
    }

    pub(crate) fn is_static(&self) -> bool {
        matches!(self.storage, FieldStorage::Static(_))
    }

    pub(crate) fn check_kind(&self, is_static: bool) -> Result<()> {
        if self.is_static() != is_static {
            return Err(IncompatibleClassChangeError(
                [
                    "Field ",
                    self.declaring_class.name(),
                    ".",
                    self.field.name(),
                    " ",
                    if self.is_static() { "is" } else { "is not" },
                    " static",
                ]
                .concat(),
            )
            .into());
        }
        Ok(())
    }

    /// Final writes are checked for each instruction, since frames share resolved references.
    pub(crate) fn check_write(&self, frame: &Frame) -> Result<()> {
        self.check_write_from(frame.class(), Some(frame.method().name()))
    }

    /// Embedding helpers without a Java frame cannot authorize constructor-only writes.
    pub(crate) fn check_write_from(&self, caller: &Arc<Class>, method: Option<&str>) -> Result<()> {
        if self.field.access_flags().contains(FieldAccessFlags::FINAL)
            && (!Arc::ptr_eq(caller, &self.declaring_class)
                || (self.declaring_class.class_file().version >= JAVA_9
                    && method
                        != Some(if self.is_static() {
                            CLASS_INITIALIZER_NAME
                        } else {
                            CONSTRUCTOR_NAME
                        })))
        {
            return Err(IllegalAccessError(
                [
                    "Cannot write final field ",
                    self.declaring_class.name(),
                    ".",
                    self.field.name(),
                    " from ",
                    caller.name(),
                    ".",
                    method.unwrap_or("<no Java frame>"),
                ]
                .concat(),
            )
            .into());
        }
        Ok(())
    }

    fn instance_slot(&self, object: &Object) -> Result<usize> {
        self.check_kind(false)?;
        let FieldStorage::Instance(slot) = self.storage else {
            return Err(InternalError("Expected instance field storage".to_owned()));
        };
        let receiver = object.class();
        if self.receivers.contains(receiver) {
            return Ok(slot);
        }
        if !is_subclass_or_same(receiver, &self.declaring_class)? {
            return Err(IncompatibleClassChangeError(
                [
                    receiver.name(),
                    " is not an instance of ",
                    self.declaring_class.name(),
                ]
                .concat(),
            )
            .into());
        }
        if let Some(caller) = &self.protected_receiver
            && !is_subclass_or_same(receiver, caller)?
        {
            return Err(IllegalAccessError(
                [
                    "Cannot access protected field ",
                    self.declaring_class.name(),
                    ".",
                    self.field.name(),
                    " on ",
                    receiver.name(),
                    " from ",
                    caller.name(),
                ]
                .concat(),
            )
            .into());
        }
        // Standalone classloader users can still change unlinked hierarchies. Only publish
        // successes once all dependencies are immutable; never cache a failed access.
        if receiver.is_linked()
            && self.declaring_class.is_linked()
            && self
                .protected_receiver
                .as_ref()
                .is_none_or(|class| class.is_linked())
        {
            self.receivers.insert(receiver);
        }
        Ok(slot)
    }

    pub(crate) fn get(&self, object: &Object) -> Result<Value> {
        Ok(object.value_at_slot(self.instance_slot(object)?)?)
    }

    pub(crate) fn put(
        &self,
        object: &mut RwLockWriteGuard<'_, Reference>,
        value: Value,
    ) -> Result<()> {
        let slot = self.instance_slot(object.as_object_ref()?)?;
        let value = self.field.checked_value(value)?;
        Ok(object.set_value_at_slot(slot, value)?)
    }

    pub(crate) fn get_static(&self) -> Result<Value> {
        self.check_kind(true)?;
        let FieldStorage::Static(storage) = &self.storage else {
            return Err(InternalError("Expected static field storage".to_owned()));
        };
        Ok(storage
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?
            .clone())
    }

    pub(crate) fn put_static(&self, value: Value) -> Result<()> {
        self.check_kind(true)?;
        let FieldStorage::Static(storage) = &self.storage else {
            return Err(InternalError("Expected static field storage".to_owned()));
        };
        let value = self.field.checked_value(value)?;
        *storage
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))? = value;
        Ok(())
    }
}

pub(crate) async fn resolve_field_ref(frame: &Frame, index: u16) -> Result<Arc<ResolvedFieldRef>> {
    let entry = frame
        .field_refs()?
        .get(index)
        .ok_or(ristretto_classfile::Error::InvalidConstantPoolIndex(index))?;
    // Preserve the interpreter's cache-hit path without upgrading its weak thread.
    if let Some(resolved) = entry.get() {
        return Ok(resolved.clone());
    }
    let thread = frame.thread()?;
    resolve_field_reference(&thread, frame.class(), entry, index).await
}

/// Resolution shared by interpreter frames and owning JIT contexts. The entry
/// belongs to this exact referring class's VM-owned constant-pool table.
pub(crate) async fn resolve_field_reference(
    thread: &crate::Thread,
    caller: &Arc<Class>,
    entry: &FieldRefEntry,
    index: u16,
) -> Result<Arc<ResolvedFieldRef>> {
    if let Some(resolved) = entry.get() {
        return Ok(resolved.clone());
    }

    let pool = caller.constant_pool();
    let (class_index, name_and_type) = pool.try_get_field_ref(index)?;
    let (name_index, descriptor_index) = pool.try_get_name_and_type(*name_and_type)?;
    let name = pool.try_get_utf8(*name_index)?.to_string();
    let descriptor = pool.try_get_utf8(*descriptor_index)?.to_string();
    let field_type = FieldType::parse(&descriptor)?;
    let target = thread
        .load_referenced_class(caller, pool.try_get_class(*class_index)?)
        .await?;
    check_jpms_class_access(thread, caller, &target)?;
    if !target
        .class_file()
        .access_flags
        .contains(ClassAccessFlags::PUBLIC)
        && !same_runtime_package(caller, &target)?
    {
        return Err(
            IllegalAccessError([caller.name(), " cannot access ", target.name()].concat()).into(),
        );
    }
    let (declaring_class, field) = target
        .resolve_field(&name, Some(&field_type))?
        .ok_or_else(|| NoSuchFieldError([target.name(), ".", &name, ":", &descriptor].concat()))?;
    let protected_receiver = check_access(thread, caller, &declaring_class, &field).await?;
    let slot = declaring_class.field_storage_slot(&field)?;
    let storage = if field.access_flags().contains(FieldAccessFlags::STATIC) {
        FieldStorage::Static(declaring_class.static_storage(slot)?)
    } else {
        FieldStorage::Instance(slot)
    };
    let resolved = Arc::new(ResolvedFieldRef {
        declaring_class,
        field,
        storage,
        protected_receiver,
        receivers: ReceiverChecks::default(),
    });
    Ok(entry.get_or_init(|| resolved).clone())
}

fn same_runtime_package(first: &Arc<Class>, second: &Arc<Class>) -> Result<bool> {
    Ok(first.same_runtime_package(second)?)
}

fn is_subclass_or_same(class: &Arc<Class>, parent: &Arc<Class>) -> Result<bool> {
    let mut current = Some(class.clone());
    while let Some(class) = current {
        if Arc::ptr_eq(&class, parent) {
            return Ok(true);
        }
        current = class.parent()?;
    }
    Ok(false)
}

async fn check_access(
    thread: &crate::Thread,
    caller: &Arc<Class>,
    class: &Arc<Class>,
    field: &Field,
) -> Result<Option<Arc<Class>>> {
    let flags = field.access_flags();
    if Arc::ptr_eq(caller, class) || flags.contains(FieldAccessFlags::PUBLIC) {
        return Ok(None);
    }
    if flags.contains(FieldAccessFlags::PRIVATE) {
        if ristretto_types::method_resolution::are_nestmates(thread, caller, class).await? {
            return Ok(None);
        }
    } else if same_runtime_package(caller, class)? {
        return Ok(None);
    } else if flags.contains(FieldAccessFlags::PROTECTED) && is_subclass_or_same(caller, class)? {
        return Ok((!flags.contains(FieldAccessFlags::STATIC)).then(|| caller.clone()));
    }
    Err(IllegalAccessError(
        [
            caller.name(),
            " cannot access field ",
            class.name(),
            ".",
            field.name(),
        ]
        .concat(),
    )
    .into())
}

#[cfg(test)]
mod tests;
