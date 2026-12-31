//! Resolved field storage shared by frames through per-class constant-pool tables.

use crate::Error::{InternalError, PoisonedLock};
use crate::JavaError::{IllegalAccessError, IncompatibleClassChangeError, NoSuchFieldError};
use crate::Result;
use crate::flat_fast;
use crate::frame::Frame;
use crate::local_variables::FrameValue;
use crate::reference_cache::ReferenceCache;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, FieldType, JAVA_9,
};
use ristretto_classloader::{
    Class, Field, FlatFieldKind, FlatObjectView, FlatReferenceMut, StaticFieldStorage, Value,
};
use ristretto_gc::sync::RwLock;
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use std::sync::atomic::{AtomicU32, Ordering};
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

/// The common receiver needs only a `type_id` comparison. Additional receiver classes are
/// checked once and retained so class-loader identity cannot be confused by address reuse.
#[derive(Debug, Default)]
struct ReceiverChecks {
    first_type_id: AtomicU32,
    first: OnceLock<Arc<Class>>,
    others: OnceLock<RwLock<AHashMap<usize, Arc<Class>>>>,
}

impl ReceiverChecks {
    fn contains(&self, class: &Arc<Class>) -> bool {
        self.contains_ref(class.as_ref())
    }

    #[inline]
    fn matches_type_id(&self, tid: u32) -> bool {
        tid != 0 && self.first_type_id.load(Ordering::Acquire) == tid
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
                .is_some_and(|others| others.read().contains_key(&(ptr as usize)))
    }

    #[inline]
    fn contains_ref_and_publish_tid(&self, class: &Class, tid: u32) -> bool {
        let ptr = std::ptr::from_ref(class);
        if let Some(first) = self.first.get()
            && std::ptr::eq(Arc::as_ptr(first), ptr)
        {
            if tid != 0 && self.first_type_id.load(Ordering::Relaxed) == 0 {
                let _ = self.first_type_id.compare_exchange(
                    0,
                    tid,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
            return true;
        }
        self.others
            .get()
            .is_some_and(|others| others.read().contains_key(&(ptr as usize)))
    }

    fn insert(&self, class: &Arc<Class>) {
        let first = self.first.get_or_init(|| class.clone());
        if !Arc::ptr_eq(first, class) {
            self.others
                .get_or_init(|| RwLock::new(AHashMap::new()))
                .write()
                .entry(Arc::as_ptr(class) as usize)
                .or_insert_with(|| class.clone());
        }
    }

    fn references_unloaded_classes(&self, unloaded_class_ptrs: &AHashSet<usize>) -> bool {
        if let Some(first) = self.first.get()
            && unloaded_class_ptrs.contains(&(Arc::as_ptr(first) as usize))
        {
            return true;
        }
        if let Some(others) = self.others.get()
            && others
                .read()
                .keys()
                .any(|key| unloaded_class_ptrs.contains(key))
        {
            return true;
        }
        false
    }
}

#[derive(Debug)]
pub(crate) struct ResolvedFieldRef {
    pub(crate) declaring_class: Arc<Class>,
    field: Arc<Field>,
    storage: FieldStorage,
    is_final: bool,
    is_volatile: bool,
    /// Cross-package protected access also constrains the receiver at execution time.
    protected_receiver: Option<Arc<Class>>,
    receivers: ReceiverChecks,
}

impl ResolvedFieldRef {
    /// Returns `true` if this resolved field reference caches any class in `unloaded_class_ptrs`.
    pub(crate) fn references_unloaded_classes(
        &self,
        unloaded_class_ptrs: &AHashSet<usize>,
    ) -> bool {
        if unloaded_class_ptrs.contains(&(Arc::as_ptr(&self.declaring_class) as usize)) {
            return true;
        }
        if let Some(protected) = &self.protected_receiver
            && unloaded_class_ptrs.contains(&(Arc::as_ptr(protected) as usize))
        {
            return true;
        }
        self.receivers
            .references_unloaded_classes(unloaded_class_ptrs)
    }

    pub(crate) fn field_name(&self) -> &str {
        self.field.name()
    }

    pub(crate) fn field_type(&self) -> &FieldType {
        self.field.field_type()
    }

    /// Constructs a [`ResolvedFieldRef`] directly from an already-resolved, access-checked
    /// `(declaring_class, field)` pair (used by compiled `MethodHandle`/`LambdaForm` thunks).
    pub(crate) fn from_pre_resolved(
        declaring_class: Arc<Class>,
        field: Arc<Field>,
    ) -> Result<Arc<Self>> {
        let slot = declaring_class.field_storage_slot(&field)?;
        let flags = field.access_flags();
        let is_final = flags.contains(FieldAccessFlags::FINAL);
        let is_volatile = flags.contains(FieldAccessFlags::VOLATILE);
        let storage = if flags.contains(FieldAccessFlags::STATIC) {
            FieldStorage::Static(declaring_class.static_storage(slot)?)
        } else {
            let layout = declaring_class.instance_layout()?;
            let (byte_offset, kind) = declaring_class.field_byte_offset(slot)?;
            let is_referent = layout.referent_byte_offset == Some(byte_offset);
            FieldStorage::Instance {
                byte_offset,
                kind,
                is_volatile,
                is_referent,
            }
        };
        Ok(Arc::new(Self {
            declaring_class,
            field,
            storage,
            is_final,
            is_volatile,
            protected_receiver: None,
            receivers: ReceiverChecks::default(),
        }))
    }

    pub(crate) fn is_static(&self) -> bool {
        matches!(self.storage, FieldStorage::Static(_))
    }

    pub(crate) fn is_volatile(&self) -> bool {
        self.field
            .access_flags()
            .contains(FieldAccessFlags::VOLATILE)
    }

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn has_protected_receiver(&self) -> bool {
        self.protected_receiver.is_some()
    }

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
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

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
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
    #[inline]
    pub(crate) fn check_write(&self, frame: &Frame) -> Result<()> {
        if !self.is_final {
            return Ok(());
        }
        self.check_write_from(frame.class(), Some(frame.method().name()))
    }

    /// Embedding helpers without a Java frame cannot authorize constructor-only writes.
    pub(crate) fn check_write_from(&self, caller: &Arc<Class>, method: Option<&str>) -> Result<()> {
        if self.is_final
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
        // Skip caching unloadable receiver subclasses on permanent declaring classes so
        // long-running frames never retain `Arc<Class>` for unloaded subclasses.
        if receiver.is_linked()
            && self.declaring_class.is_linked()
            && self
                .protected_receiver
                .as_ref()
                .is_none_or(|class| class.is_linked())
            && (!receiver.is_unloadable() || self.declaring_class.is_unloadable())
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
        let tid = flat_fast::header_type_id(href);
        if !self.receivers.matches_type_id(tid) {
            let receiver = flat_fast::header_class_ref(gc, href)?;
            if !self.receivers.contains_ref_and_publish_tid(receiver, tid) {
                return None;
            }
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
        let tid = flat_fast::header_type_id(href);
        if !self.receivers.matches_type_id(tid) {
            let Some(receiver) = flat_fast::header_class_ref(gc, href) else {
                return Ok(false);
            };
            if !self.receivers.contains_ref_and_publish_tid(receiver, tid) {
                return Ok(false);
            }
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

    /// Lock-free, zero-refcount `getstatic` directly into a [`FrameValue`].
    ///
    /// For reference static fields, requires `unpinned == true` so the active thread's
    /// `FrameRootScanner` keeps the loaded `HeapRef` rooted without allocating a `GlobalRoot`.
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "JVM primitive bit-reinterpretation from 64-bit static mirror cell"
    )]
    pub(crate) fn try_get_static_frame(&self, unpinned: bool) -> Option<FrameValue> {
        let FieldStorage::Static(storage) = &self.storage else {
            return None;
        };
        let kind = storage.kind();
        if kind == FlatFieldKind::Reference && !unpinned {
            return None;
        }
        let bits = storage.load_raw(self.is_volatile);
        Some(match kind {
            FlatFieldKind::Boolean
            | FlatFieldKind::Byte
            | FlatFieldKind::Char
            | FlatFieldKind::Short
            | FlatFieldKind::Int => FrameValue::Int(bits as i32),
            FlatFieldKind::Long => FrameValue::Long(bits as i64),
            FlatFieldKind::Float => FrameValue::Float(f32::from_bits(bits as u32)),
            FlatFieldKind::Double => FrameValue::Double(f64::from_bits(bits)),
            FlatFieldKind::Reference => {
                FrameValue::Object(HeapRef::from_header(bits as usize as *mut ObjectHeader))
            }
        })
    }

    /// Lock-free `putstatic` for primitive static fields (returns `false` for references or type mismatches).
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "JVM primitive narrowing and two's-complement bit storage in 64-bit static cell"
    )]
    pub(crate) fn try_put_static_primitive(&self, value: FrameValue) -> bool {
        let FieldStorage::Static(storage) = &self.storage else {
            return false;
        };
        let bits = match (storage.kind(), value) {
            (FlatFieldKind::Boolean, FrameValue::Int(v)) => i64::from(v & 1) as u64,
            (FlatFieldKind::Byte, FrameValue::Int(v)) => i64::from(v as i8) as u64,
            (FlatFieldKind::Char, FrameValue::Int(v)) => u64::from(v as u16),
            (FlatFieldKind::Short, FrameValue::Int(v)) => i64::from(v as i16) as u64,
            (FlatFieldKind::Int, FrameValue::Int(v)) => i64::from(v) as u64,
            (FlatFieldKind::Long, FrameValue::Long(v)) => v as u64,
            (FlatFieldKind::Float, FrameValue::Float(v)) => u64::from(v.to_bits()),
            (FlatFieldKind::Double, FrameValue::Double(v)) => v.to_bits(),
            _ => return false,
        };
        storage.store_primitive_raw(bits, self.is_volatile);
        true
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
        let ordering = if self.is_volatile() {
            Ordering::SeqCst
        } else {
            Ordering::Relaxed
        };
        storage
            .load_ordered(ordering)
            .map_err(|error| PoisonedLock(error.to_string()))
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
        let ordering = if self.is_volatile() {
            Ordering::SeqCst
        } else {
            Ordering::Relaxed
        };
        storage
            .store_ordered(value, ordering)
            .map_err(|error| PoisonedLock(error.to_string()))
    }
}

pub(crate) async fn resolve_field_ref(frame: &Frame, index: u16) -> Result<Arc<ResolvedFieldRef>> {
    let field_refs = frame.field_refs()?;
    if !field_refs.is_invalidated() {
        let Some(entry) = field_refs.get(index) else {
            return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(index).into());
        };
        // Preserve the interpreter's cache-hit path without upgrading its weak thread.
        if let Some(resolved) = entry.get() {
            return Ok(resolved.clone());
        }
        let thread = frame.thread()?;
        return resolve_field_reference_in_class_file(
            &thread,
            frame.class(),
            frame.class_file(),
            entry,
            index,
        )
        .await;
    }
    let thread = frame.thread()?;
    let fresh_refs = thread
        .vm()?
        .field_ref_cache()
        .for_class_file(frame.class(), frame.method_class_file());
    let Some(entry) = fresh_refs.get(index) else {
        return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(index).into());
    };
    if let Some(resolved) = entry.get() {
        return Ok(resolved.clone());
    }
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
    let name_java = pool.try_get_utf8(*name_index)?;
    let descriptor_java = pool.try_get_utf8(*descriptor_index)?;
    FieldType::validate_descriptor(descriptor_java)?;
    let target = crate::instruction::resolve_symbolic_class(
        thread,
        caller,
        pool.try_get_class(*class_index)?,
    )
    .await?;
    let name = name_java.to_str_lossy();
    let (declaring_class, field) = target
        .resolve_field_by_descriptor(name.as_ref(), descriptor_java.as_bytes())?
        .ok_or_else(|| {
            let descriptor = descriptor_java.to_str_lossy();
            NoSuchFieldError([target.name(), ".", name.as_ref(), ":", descriptor.as_ref()].concat())
        })?;
    let protected_receiver =
        check_access(thread, caller, &target, &declaring_class, &field).await?;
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
    let flags = field.access_flags();
    let is_final = flags.contains(FieldAccessFlags::FINAL);
    let is_volatile = flags.contains(FieldAccessFlags::VOLATILE);
    let resolved = Arc::new(ResolvedFieldRef {
        declaring_class,
        field,
        storage,
        is_final,
        is_volatile,
        protected_receiver,
        receivers: ReceiverChecks::default(),
    });
    Ok(entry.get_or_init(|| resolved).clone())
}

/// Synchronously resolves a constant-pool field reference when the target class is already
/// loaded/linked and access checks succeed without async nestmate resolution.
///
/// Returns `None` on any miss or failure so the caller falls back cleanly to async
/// [`resolve_field_reference_in_class_file`].
pub(crate) fn try_resolve_field_ref_sync(
    vm: &crate::VM,
    caller: &Arc<Class>,
    class_file: &ristretto_classfile::ClassFile<'static>,
    entry: &FieldRefEntry,
    index: u16,
) -> Option<Arc<ResolvedFieldRef>> {
    if let Some(resolved) = entry.get() {
        return Some(resolved.clone());
    }
    let pool = &class_file.constant_pool;
    let (class_index, name_and_type) = pool.try_get_field_ref(index).ok()?;
    let (name_index, descriptor_index) = pool.try_get_name_and_type(*name_and_type).ok()?;
    let name_java = pool.try_get_utf8(*name_index).ok()?;
    let descriptor_java = pool.try_get_utf8(*descriptor_index).ok()?;
    FieldType::validate_descriptor(descriptor_java).ok()?;
    let target = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
        vm,
        caller,
        pool.try_get_class(*class_index).ok()?,
    )?;
    let name = name_java.to_str_lossy();
    let (declaring_class, field) = target
        .resolve_field_by_descriptor(name.as_ref(), descriptor_java.as_bytes())
        .ok()??;
    let flags = field.access_flags();
    let protected_receiver =
        if Arc::ptr_eq(caller, &declaring_class) || flags.contains(FieldAccessFlags::PUBLIC) {
            None
        } else if flags.contains(FieldAccessFlags::PRIVATE) {
            return None;
        } else if same_runtime_package(caller, &declaring_class).ok()? {
            None
        } else if flags.contains(FieldAccessFlags::PROTECTED)
            && is_subclass_or_same(caller, &declaring_class).ok()?
            && (flags.contains(FieldAccessFlags::STATIC)
                || is_subclass_or_same(&target, caller).ok()?
                || is_subclass_or_same(caller, &target).ok()?)
        {
            (!flags.contains(FieldAccessFlags::STATIC)).then(|| caller.clone())
        } else {
            return None;
        };
    enforce_field_loading_constraints(caller, &declaring_class, &field).ok()?;
    let slot = declaring_class.field_storage_slot(&field).ok()?;
    let storage = if flags.contains(FieldAccessFlags::STATIC) {
        FieldStorage::Static(declaring_class.static_storage(slot).ok()?)
    } else {
        let layout = declaring_class.instance_layout().ok()?;
        let (byte_offset, kind) = declaring_class.field_byte_offset(slot).ok()?;
        let is_volatile = flags.contains(FieldAccessFlags::VOLATILE);
        let is_referent = layout.referent_byte_offset == Some(byte_offset);
        FieldStorage::Instance {
            byte_offset,
            kind,
            is_volatile,
            is_referent,
        }
    };
    let is_final = flags.contains(FieldAccessFlags::FINAL);
    let is_volatile = flags.contains(FieldAccessFlags::VOLATILE);
    let resolved = Arc::new(ResolvedFieldRef {
        declaring_class,
        field,
        storage,
        is_final,
        is_volatile,
        protected_receiver,
        receivers: ReceiverChecks::default(),
    });
    Some(entry.get_or_init(|| resolved).clone())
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
    target: &Arc<Class>,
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
    } else if flags.contains(FieldAccessFlags::PROTECTED)
        && is_subclass_or_same(caller, class)?
        && (flags.contains(FieldAccessFlags::STATIC)
            || is_subclass_or_same(target, caller)?
            || is_subclass_or_same(caller, target)?)
    {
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
