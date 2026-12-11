//! Resolved field storage shared by frames through per-class constant-pool tables.

use crate::Error::{InternalError, PoisonedLock};
use crate::JavaError::{IllegalAccessError, IncompatibleClassChangeError, NoSuchFieldError};
use crate::Result;
use crate::flat_fast;
use crate::frame::Frame;
use crate::local_variables::FrameValue;
use crate::reference_cache::ReferenceCache;
use dashmap::DashMap;
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, FieldType, JAVA_9,
};
use ristretto_classloader::{
    Class, Field, FlatFieldKind, FlatObjectView, FlatReferenceMut, StaticFieldStorage, Value,
};
use ristretto_gc::{GarbageCollector, HeapRef};
use std::sync::{Arc, OnceLock};

pub(crate) type FieldRefEntry = OnceLock<Arc<ResolvedFieldRef>>;
pub(crate) type FieldRefCache = ReferenceCache<FieldRefEntry>;

#[derive(Debug)]
enum FieldStorage {
    Instance {
        byte_offset: u32,
        kind: FlatFieldKind,
        is_volatile: bool,
        is_referent: bool,
    },
    Static(Arc<StaticFieldStorage>),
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
        self.contains_ref(class.as_ref())
    }

    #[inline]
    fn contains_ref(&self, class: &Class) -> bool {
        let ptr = std::ptr::from_ref(class);
        self.first
            .get()
            .is_some_and(|first| std::ptr::eq(Arc::as_ptr(first), ptr))
            || self
                .others
                .get()
                .is_some_and(|others| others.contains_key(&(ptr as usize)))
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
    pub(crate) fn field_name(&self) -> &str {
        self.field.name()
    }

    pub(crate) fn field_type(&self) -> &FieldType {
        self.field.field_type()
    }

    pub(crate) fn is_static(&self) -> bool {
        matches!(self.storage, FieldStorage::Static(_))
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn is_volatile(&self) -> bool {
        self.field
            .access_flags()
            .contains(FieldAccessFlags::VOLATILE)
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn has_protected_receiver(&self) -> bool {
        self.protected_receiver.is_some()
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn raw_instance_layout(&self) -> Option<(u32, FlatFieldKind, bool, bool)> {
        match self.storage {
            FieldStorage::Instance {
                byte_offset,
                kind,
                is_volatile,
                is_referent,
            } => Some((byte_offset, kind, is_volatile, is_referent)),
            FieldStorage::Static(_) => None,
        }
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn static_storage_arc(&self) -> Option<Arc<StaticFieldStorage>> {
        match &self.storage {
            FieldStorage::Static(storage) => Some(storage.clone()),
            FieldStorage::Instance { .. } => None,
        }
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

    fn instance_layout_info(
        &self,
        object: &FlatObjectView<'_>,
    ) -> Result<(u32, FlatFieldKind, bool, bool)> {
        self.check_kind(false)?;
        let FieldStorage::Instance {
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        } = self.storage
        else {
            return Err(InternalError("Expected instance field storage".to_owned()));
        };
        let receiver = object.class();
        if self.receivers.contains(receiver) {
            return Ok((byte_offset, kind, is_volatile, is_referent));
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
        Ok((byte_offset, kind, is_volatile, is_referent))
    }

    /// Zero-refcount fast path for `getfield` when the receiver class is already validated.
    /// Returns `None` on first-seen receiver subclass so caller runs full validation once.
    #[inline]
    pub(crate) fn try_get_raw(&self, gc: &GarbageCollector, href: HeapRef) -> Option<FrameValue> {
        let FieldStorage::Instance {
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        } = self.storage
        else {
            return None;
        };
        let receiver = flat_fast::header_class_ref(gc, href)?;
        if !self.receivers.contains_ref(receiver) {
            return None;
        }
        Some(flat_fast::read_field(
            gc,
            href,
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        ))
    }

    /// Zero-refcount fast path for `putfield` when the receiver class is already validated.
    /// Returns `Ok(false)` on first-seen receiver subclass or type mismatch so caller runs full validation.
    #[inline]
    pub(crate) fn try_put_raw(
        &self,
        gc: &GarbageCollector,
        href: HeapRef,
        value: FrameValue,
    ) -> Result<bool> {
        let FieldStorage::Instance {
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        } = self.storage
        else {
            return Ok(false);
        };
        let Some(receiver) = flat_fast::header_class_ref(gc, href) else {
            return Ok(false);
        };
        if !self.receivers.contains_ref(receiver) {
            return Ok(false);
        }
        // Validate FrameValue variant matches FlatFieldKind (identical to Field::checked_value,
        // without allocating or rooting Value).
        let compatible = matches!(
            (kind, value),
            (
                FlatFieldKind::Boolean
                    | FlatFieldKind::Byte
                    | FlatFieldKind::Char
                    | FlatFieldKind::Short
                    | FlatFieldKind::Int,
                FrameValue::Int(_)
            ) | (FlatFieldKind::Long, FrameValue::Long(_))
                | (FlatFieldKind::Float, FrameValue::Float(_))
                | (FlatFieldKind::Double, FrameValue::Double(_))
                | (FlatFieldKind::Reference, FrameValue::Object(_))
        );
        if !compatible {
            return Ok(false);
        }
        flat_fast::write_field(gc, href, byte_offset, kind, value, is_volatile, is_referent)?;
        Ok(true)
    }

    pub(crate) fn get(&self, object: &FlatObjectView<'_>) -> Result<Value> {
        let (byte_offset, kind, is_volatile, is_referent) = self.instance_layout_info(object)?;
        Ok(object.value_at_offset(byte_offset, kind, is_volatile, is_referent))
    }

    pub(crate) fn put(&self, object: &mut FlatReferenceMut<'_>, value: Value) -> Result<()> {
        let object = object.as_object_mut()?;
        let (byte_offset, kind, is_volatile, is_referent) = self.instance_layout_info(object)?;
        let value = self.field.checked_value(value)?;
        Ok(object.set_value_at_offset(byte_offset, kind, is_volatile, is_referent, value)?)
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

    /// Zero-refcount fast read of an already-initialized static field into a [`FrameValue`].
    #[inline]
    pub(crate) fn try_get_static_raw(&self) -> Option<FrameValue> {
        let FieldStorage::Static(storage) = &self.storage else {
            return None;
        };
        if !matches!(self.declaring_class.is_initialized(), Ok(true)) {
            return None;
        }
        let guard = storage.read().ok()?;
        Some(FrameValue::from_value(&guard))
    }

    /// Fast write of an already-initialized primitive or null static field from a [`FrameValue`].
    /// Returns `Ok(false)` for non-null references or uninitialized classes so caller falls back.
    #[inline]
    pub(crate) fn try_put_static_raw(
        &self,
        gc: &Arc<GarbageCollector>,
        value: FrameValue,
    ) -> Result<bool> {
        let FieldStorage::Static(storage) = &self.storage else {
            return Ok(false);
        };
        if !matches!(self.declaring_class.is_initialized(), Ok(true)) {
            return Ok(false);
        }
        let owned = match (self.field.field_type(), value) {
            (
                FieldType::Base(
                    ristretto_classfile::BaseType::Boolean
                    | ristretto_classfile::BaseType::Byte
                    | ristretto_classfile::BaseType::Char
                    | ristretto_classfile::BaseType::Short
                    | ristretto_classfile::BaseType::Int,
                ),
                FrameValue::Int(v),
            ) => Value::Int(v),
            (FieldType::Base(ristretto_classfile::BaseType::Long), FrameValue::Long(v)) => {
                Value::Long(v)
            }
            (FieldType::Base(ristretto_classfile::BaseType::Float), FrameValue::Float(v)) => {
                Value::Float(v)
            }
            (FieldType::Base(ristretto_classfile::BaseType::Double), FrameValue::Double(v)) => {
                Value::Double(v)
            }
            (FieldType::Object(_) | FieldType::Array(_), FrameValue::Object(href)) => {
                if href.is_null() {
                    Value::Object(None)
                } else if let Some(obj) =
                    ristretto_classloader::GcObject::from_heap_ref_rooted(gc, href)
                {
                    Value::Object(Some(obj))
                } else {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        };
        let checked = self.field.checked_value(owned)?;
        *storage
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))? = checked;
        Ok(true)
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
    let Some(entry) = frame.field_refs()?.get(index) else {
        return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(index).into());
    };
    // Preserve the interpreter's cache-hit path without upgrading its weak thread.
    if let Some(resolved) = entry.get() {
        return Ok(resolved.clone());
    }
    let thread = frame.thread()?;
    resolve_field_reference_in_class_file(&thread, frame.class(), frame.class_file(), entry, index)
        .await
}

/// Resolution shared by interpreter frames and owning JIT contexts. The entry
/// belongs to this exact referring class's VM-owned constant-pool table.
pub(crate) async fn resolve_field_reference(
    thread: &crate::Thread,
    caller: &Arc<Class>,
    entry: &FieldRefEntry,
    index: u16,
) -> Result<Arc<ResolvedFieldRef>> {
    if caller.redefinition_version() == 0 {
        resolve_field_reference_in_class_file(thread, caller, caller.class_file(), entry, index)
            .await
    } else {
        let cf = caller.current_class_file();
        resolve_field_reference_in_class_file(thread, caller, &cf, entry, index).await
    }
}

/// Resolution against a specific `ClassFile` constant pool (EMCP-safe across class redefinition).
pub(crate) async fn resolve_field_reference_in_class_file(
    thread: &crate::Thread,
    caller: &Arc<Class>,
    class_file: &ristretto_classfile::ClassFile<'static>,
    entry: &FieldRefEntry,
    index: u16,
) -> Result<Arc<ResolvedFieldRef>> {
    if let Some(resolved) = entry.get() {
        return Ok(resolved.clone());
    }

    let pool = &class_file.constant_pool;
    let (class_index, name_and_type) = pool.try_get_field_ref(index)?;
    let (name_index, descriptor_index) = pool.try_get_name_and_type(*name_and_type)?;
    let name = pool.try_get_utf8(*name_index)?.to_string();
    let descriptor = pool.try_get_utf8(*descriptor_index)?.to_string();
    let field_type = FieldType::parse(&descriptor)?;
    let target = crate::instruction::resolve_symbolic_class(
        thread,
        caller,
        pool.try_get_class(*class_index)?,
    )
    .await?;
    let (declaring_class, field) = target
        .resolve_field(&name, Some(&field_type))?
        .ok_or_else(|| NoSuchFieldError([target.name(), ".", &name, ":", &descriptor].concat()))?;
    let protected_receiver = check_access(thread, caller, &declaring_class, &field).await?;
    enforce_field_loading_constraints(caller, &declaring_class, &field)?;
    let slot = declaring_class.field_storage_slot(&field)?;
    let storage = if field.access_flags().contains(FieldAccessFlags::STATIC) {
        FieldStorage::Static(declaring_class.static_storage(slot)?)
    } else {
        let layout = declaring_class.instance_layout()?;
        let (byte_offset, kind) = declaring_class.field_byte_offset(slot)?;
        let is_volatile = field.access_flags().contains(FieldAccessFlags::VOLATILE);
        let is_referent = layout.referent_byte_offset == Some(byte_offset);
        FieldStorage::Instance {
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        }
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

/// Enforces JVMS §5.3.4 / §5.4.3.2 loading constraints between `caller` and `declaring`
/// class loaders for the field's reference type.
fn enforce_field_loading_constraints(
    caller: &Arc<Class>,
    declaring: &Arc<Class>,
    field: &Field,
) -> Result<()> {
    let (Some(source), Some(target)) = (caller.class_loader()?, declaring.class_loader()?) else {
        return Ok(());
    };
    if Arc::ptr_eq(&source, &target) {
        return Ok(());
    }
    let mut component = field.field_type();
    while let FieldType::Array(inner) = component {
        component = inner;
    }
    if let FieldType::Object(name) = component {
        source.constrain(&target, name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
