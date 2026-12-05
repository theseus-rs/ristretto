use crate::Error::{FieldNotFound, InternalError, MethodNotFound, PoisonedLock};
use crate::field::FieldKey;
use crate::{ClassLoader, Field, Method, Result, Value};
use ahash::AHashMap;
use indexmap::IndexMap;
use portable_atomic::AtomicU64;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{
    BaseType, CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, Constant,
    ConstantPool, FieldAccessFlags, FieldType, JavaStr, JavaString, MethodAccessFlags,
};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ReferenceKind, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY, TypeDescriptor, align_granule,
};
use std::borrow::Cow;
use std::fmt::{Debug, Display};
use std::hash::Hash;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{
    Arc, LazyLock, LockResult, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
};
use tokio::sync::Notify;

mod method_resolution;
pub use method_resolution::{MethodResolutionError, ResolvedMethod};

/// Storage kind of a packed instance field in a flat Immix Java object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlatFieldKind {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
    Reference,
}

impl FlatFieldKind {
    /// Classifies a JVM [`FieldType`] into its flat inline storage kind.
    #[must_use]
    pub fn from_field_type(field_type: &FieldType) -> Self {
        match field_type {
            FieldType::Base(BaseType::Boolean) => Self::Boolean,
            FieldType::Base(BaseType::Byte) => Self::Byte,
            FieldType::Base(BaseType::Char) => Self::Char,
            FieldType::Base(BaseType::Short) => Self::Short,
            FieldType::Base(BaseType::Int) => Self::Int,
            FieldType::Base(BaseType::Long) => Self::Long,
            FieldType::Base(BaseType::Float) => Self::Float,
            FieldType::Base(BaseType::Double) => Self::Double,
            FieldType::Object(_) | FieldType::Array(_) => Self::Reference,
        }
    }

    /// Natural size and alignment in bytes inside a flat Immix instance.
    #[must_use]
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Boolean | Self::Byte => 1,
            Self::Char | Self::Short => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
            Self::Reference => size_of::<HeapRef>(),
        }
    }

    /// Packing priority (smaller numbers are placed first inside a class level):
    /// references grouped contiguously first, then 8B, 4B, 2B, 1B primitives.
    #[must_use]
    const fn pack_order(self) -> u8 {
        match self {
            Self::Reference => 0,
            Self::Long | Self::Double => 1,
            Self::Int | Self::Float => 2,
            Self::Char | Self::Short => 3,
            Self::Boolean | Self::Byte => 4,
        }
    }
}

/// Encodes a [`Value`] into the raw 64-bit mirror representation used by lock-free JIT statics.
#[inline]
fn encode_static_raw(value: &Value) -> u64 {
    match value {
        #[expect(clippy::cast_sign_loss, reason = "two's-complement bit preservation")]
        Value::Int(v) => i64::from(*v) as u64,
        #[expect(clippy::cast_sign_loss, reason = "two's-complement bit preservation")]
        Value::Long(v) => *v as u64,
        Value::Float(v) => u64::from(v.to_bits()),
        Value::Double(v) => v.to_bits(),
        Value::Object(None) | Value::Unused => 0,
        Value::Object(Some(obj)) => obj.header_ptr() as usize as u64,
    }
}

/// Decodes a primitive [`FlatFieldKind`] from its raw 64-bit atomic mirror cell.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "JVM primitive bit-reinterpretation from 64-bit static cell"
)]
fn decode_static_primitive(kind: FlatFieldKind, bits: u64) -> Value {
    match kind {
        FlatFieldKind::Boolean
        | FlatFieldKind::Byte
        | FlatFieldKind::Char
        | FlatFieldKind::Short
        | FlatFieldKind::Int => Value::Int(bits as i32),
        FlatFieldKind::Long => Value::Long(bits as i64),
        FlatFieldKind::Float => Value::Float(f32::from_bits(bits as u32)),
        FlatFieldKind::Double => Value::Double(f64::from_bits(bits)),
        FlatFieldKind::Reference => Value::Object(None),
    }
}

/// Lock-free mirrored storage for a single Java static field.
///
/// - Primitive static reads (`getstatic`) and writes (`putstatic`) operate directly on `raw`
///   without acquiring any lock, keeping JIT, interpreter, reflection, `Unsafe`, and `VarHandle`
///   100% coherent.
/// - Reference static reads (`getstatic`) from JIT load the raw `HeapRef` directly from `raw`,
///   while `value` keeps the strongly-rooted `Value::Object(Option<GcObject>)` alive in the GC.
#[derive(Debug)]
pub struct StaticFieldStorage {
    raw: AtomicU64,
    kind: FlatFieldKind,
    value: RwLock<Value>,
}

/// Read guard returned by [`StaticFieldStorage::read`].
#[derive(Debug)]
pub enum StaticFieldReadGuard<'a> {
    Inline(Value),
    Locked(RwLockReadGuard<'a, Value>),
}

impl Deref for StaticFieldReadGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        match self {
            Self::Inline(v) => v,
            Self::Locked(g) => g,
        }
    }
}

/// Write guard returned by [`StaticFieldStorage::write`]; mirrors writes to `raw` on drop.
#[derive(Debug)]
pub struct StaticFieldWriteGuard<'a> {
    raw: &'a AtomicU64,
    guard: RwLockWriteGuard<'a, Value>,
}

impl Deref for StaticFieldWriteGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        &self.guard
    }
}

impl DerefMut for StaticFieldWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Value {
        &mut self.guard
    }
}

impl Drop for StaticFieldWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.raw
            .store(encode_static_raw(&self.guard), Ordering::Release);
    }
}

impl StaticFieldStorage {
    /// Creates a new mirrored static field storage cell.
    #[must_use]
    pub fn new(kind: FlatFieldKind, initial: Value) -> Self {
        let raw = AtomicU64::new(encode_static_raw(&initial));
        Self {
            raw,
            kind,
            value: RwLock::new(initial),
        }
    }

    /// Reads the current static field value (lock-free for primitives).
    ///
    /// # Errors
    /// Returns a lock poison error if the backing reference lock was poisoned.
    #[inline]
    pub fn read(&self) -> LockResult<StaticFieldReadGuard<'_>> {
        if self.kind != FlatFieldKind::Reference {
            let bits = self.raw.load(Ordering::Acquire);
            return Ok(StaticFieldReadGuard::Inline(decode_static_primitive(
                self.kind, bits,
            )));
        }
        match self.value.read() {
            Ok(g) => Ok(StaticFieldReadGuard::Locked(g)),
            Err(e) => Err(std::sync::PoisonError::new(StaticFieldReadGuard::Locked(
                e.into_inner(),
            ))),
        }
    }

    /// Acquires exclusive mutable access to the static field, syncing the raw mirror on drop.
    ///
    /// # Errors
    /// Returns a lock poison error if the backing lock was poisoned.
    #[inline]
    pub fn write(&self) -> LockResult<StaticFieldWriteGuard<'_>> {
        match self.value.write() {
            Ok(mut guard) => {
                if self.kind != FlatFieldKind::Reference {
                    *guard = decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                }
                Ok(StaticFieldWriteGuard {
                    raw: &self.raw,
                    guard,
                })
            }
            Err(e) => {
                let mut guard = e.into_inner();
                if self.kind != FlatFieldKind::Reference {
                    *guard = decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                }
                Err(std::sync::PoisonError::new(StaticFieldWriteGuard {
                    raw: &self.raw,
                    guard,
                }))
            }
        }
    }

    /// Returns a pinned pointer to the 64-bit raw atomic cell for direct JIT `getstatic`/`putstatic`.
    #[inline]
    #[must_use]
    pub fn raw_cell_ptr(&self) -> *const AtomicU64 {
        &raw const self.raw
    }

    /// Returns the field's [`FlatFieldKind`].
    #[inline]
    #[must_use]
    pub const fn kind(&self) -> FlatFieldKind {
        self.kind
    }
}

/// Packed flat instance layout computed once when linking a class.
#[derive(Clone, Debug)]
pub struct InstanceLayout {
    pub fields: Box<[Arc<Field>]>,
    /// Byte offset from `ObjectHeader` start (`>= HEADER_SIZE`) for each field slot `0..fields.len()`.
    pub slot_offsets: Box<[u32]>,
    /// Flat inline storage kind for each field slot `0..fields.len()`.
    pub slot_kinds: Box<[FlatFieldKind]>,
    /// Byte offsets of all reference fields (including inherited ones) for enum-free GC tracing.
    pub ref_offsets: Box<[u32]>,
    /// Unpadded byte end of fields so subclasses pack right after their parent with zero offset drift.
    pub raw_instance_end: u32,
    /// Total 16-byte-aligned allocation size in bytes (including the 16-byte `ObjectHeader`).
    pub instance_size: u32,
    pub reference_kind: Option<ReferenceKind>,
    reference_fields: Option<Arc<ReferenceSlots>>,
    /// Byte offset of `java.lang.ref.Reference.referent` when `reference_kind.is_some()`.
    pub referent_byte_offset: Option<u32>,
}

/// Pack a class's declared fields starting at `start_offset`, preserving inherited offsets verbatim.
fn pack_class_fields(
    parent_layout: Option<&InstanceLayout>,
    declared_fields: &[Arc<Field>],
) -> (Vec<u32>, Vec<FlatFieldKind>, Vec<u32>, u32, u32) {
    let mut slot_offsets = parent_layout.map_or_else(Vec::new, |l| l.slot_offsets.to_vec());
    let mut slot_kinds = parent_layout.map_or_else(Vec::new, |l| l.slot_kinds.to_vec());
    let mut ref_offsets = parent_layout.map_or_else(Vec::new, |l| l.ref_offsets.to_vec());
    let mut cursor = parent_layout.map_or(HEADER_SIZE, |l| l.raw_instance_end as usize);

    let inherited = slot_offsets.len();
    slot_offsets.resize(inherited + declared_fields.len(), 0);
    let mut order: Vec<(usize, FlatFieldKind)> = declared_fields
        .iter()
        .enumerate()
        .map(|(i, f)| (i, FlatFieldKind::from_field_type(f.field_type())))
        .collect();
    for &(_, kind) in &order {
        slot_kinds.push(kind);
    }
    order.sort_by_key(|&(i, kind)| (kind.pack_order(), i));
    for (local_idx, kind) in order {
        let align = kind.byte_size();
        let offset = (cursor + align - 1) & !(align - 1);
        let offset_u32 = u32::try_from(offset).unwrap_or(u32::MAX);
        if let Some(slot) = slot_offsets.get_mut(inherited + local_idx) {
            *slot = offset_u32;
        }
        if kind == FlatFieldKind::Reference {
            ref_offsets.push(offset_u32);
        }
        cursor = offset + align;
    }
    let raw_end = u32::try_from(cursor).unwrap_or(u32::MAX);
    let instance_size = u32::try_from(align_granule(cursor.max(HEADER_SIZE))).unwrap_or(u32::MAX);
    (
        slot_offsets,
        slot_kinds,
        ref_offsets,
        raw_end,
        instance_size,
    )
}

#[derive(Debug)]
struct ReferenceSlots {
    referent: Option<usize>,
    discovered: Option<usize>,
    queue: Option<usize>,
}

/// Instance fields owned by java.lang.ref.Reference and accessed by the VM.
#[derive(Clone, Copy, Debug)]
pub enum JavaReferenceField {
    /// Conditional reference to the target.
    Referent,
    /// Link in the pending-reference chain.
    Discovered,
    /// Queue supplied to the Reference constructor.
    Queue,
}

impl JavaReferenceField {
    fn definition(self) -> (&'static str, &'static str) {
        match self {
            Self::Referent => ("referent", "java/lang/Object"),
            Self::Discovered => ("discovered", "java/lang/ref/Reference"),
            Self::Queue => ("queue", "java/lang/ref/ReferenceQueue"),
        }
    }

    fn declared_index(self, fields: &[Arc<Field>]) -> Option<usize> {
        let (name, target) = self.definition();
        fields.iter().position(|field| {
            field.name() == name
                && matches!(field.field_type(), FieldType::Object(t) if t == target)
        })
    }

    fn missing(self) -> crate::Error {
        FieldNotFound {
            class_name: "java/lang/ref/Reference".to_owned(),
            field_name: self.definition().0.to_owned(),
        }
    }
}

/// A list of methods that are designated as polymorphic in the Java Virtual Machine.
///
/// Polymorphic methods can accept different argument types and return types at different call
/// sites, even though they have a single method descriptor in the class file. The JVM uses a
/// special invokedynamic mechanism to dispatch these methods.
///
/// Each entry is a tuple of (`class_name`, `method_name`, `method_descriptor`) that identifies a
/// polymorphic method. `VarHandle` access modes with a fixed result also match the return descriptor.
///
/// These methods are primarily used with method handles and the invokedynamic instruction
/// in Java's reflection and lambda implementations.
///
/// TODO: This implementation should likely be refactored to use a more dynamic approach that looks
///       for the `PolymorphicSignature` annotation in the method attributes, rather than hardcoding
///       the method names and classes.
pub static POLYMORPHIC_METHODS: LazyLock<AHashMap<(&'static str, &'static str), &'static str>> =
    LazyLock::new(|| {
        let mut map = AHashMap::default();
        // MethodHandle polymorphic methods
        map.insert(
            ("java/lang/invoke/MethodHandle", "invoke"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "invokeBasic"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "invokeExact"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToInterface"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToNative"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToSpecial"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToStatic"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToVirtual"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        // VarHandle signature-polymorphic methods as defined by JVMS §5.4.3.5.
        // These method names are part of the public java.lang.invoke.VarHandle API
        // and are stable across Java versions.
        map.insert(
            ("java/lang/invoke/VarHandle", "get"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "set"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getVolatile"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setVolatile"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getOpaque"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setOpaque"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setRelease"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndSet"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchange"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchangeAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchangeRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetPlain"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSet"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetAcquire"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetRelease"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSet"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSetAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSetRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAdd"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAddAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAddRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOr"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOrAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOrRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAnd"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAndAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAndRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXor"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXorAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXorRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map
    });

/// Represents the initialization state of a class.
///
/// This follows the
/// [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5)
/// for class initialization.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InitializationState {
    /// The class has been loaded but not yet initialized.
    #[default]
    NotInitialized,
    /// The class is currently being initialized by the specified thread ID.
    BeingInitialized {
        /// The ID of the thread that is initializing the class.
        thread_id: u64,
    },
    /// The class has been successfully initialized.
    Initialized,
    /// The class initialization failed with an error message.
    Failed {
        /// The error message describing why initialization failed.
        error: String,
    },
}

/// The action to take after calling `begin_initialization`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitializationAction {
    /// The class needs to be initialized by the calling thread.
    ShouldInitialize,
    /// The class is already being initialized by the calling thread (recursive init).
    AlreadyInitializing,
    /// The class has already been fully initialized.
    AlreadyInitialized,
    /// Another thread is initializing the class; the caller should wait.
    WaitForInitialization,
    /// The class initialization previously failed.
    Failed {
        /// The error message from the failed initialization.
        error: String,
    },
}

/// Swappable payload installed when a class is redefined or retransformed via
/// `java.lang.instrument.Instrumentation`.
#[derive(Debug)]
struct RedefinedClassPayload {
    version: u64,
    class_file: Arc<ClassFile<'static>>,
    methods: IndexMap<String, Arc<Method>>,
    source_file: Option<String>,
}

/// A representation of a Java class.
///
/// # Field Initialization Semantics (HotSpot-Compatible)
///
/// This class implements field initialization following the JVM Specification and `HotSpot` behavior:
///
/// ## Static Fields ([JLS §12.4](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4))
///
/// Static fields are initialized during **class initialization**, NOT during class loading:
///
/// 1. **Loading**: Class is loaded and linked; static storage is allocated and zeroed
/// 2. **Preparation**: Compile-time constants (primitive/String with `ConstantValue`) get their values
/// 3. **Initialization**: `<clinit>` runs, executing field initializers and static blocks in textual order
///
/// ### Compile-Time Constants ([JLS §15.28](https://docs.oracle.com/javase/specs/jls/se25/html/jls-15.html#jls-15.28))
///
/// Fields declared as `static final` with a constant expression value:
/// - Are set from the `ConstantValue` attribute during preparation
/// - Do NOT trigger class initialization when accessed (values are inlined by compiler)
/// - Example: `static final int X = 42;`
///
/// ### Initialization Failure
///
/// If `<clinit>` throws an exception:
/// - Static fields may be partially initialized (no rollback)
/// - Class is marked as `Failed` (Erroneous state)
/// - All future accesses throw `NoClassDefFoundError`
///
/// ## Instance Fields ([JLS §12.5](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.5))
///
/// Instance fields are initialized during **object construction**, NOT during class loading:
///
/// 1. **Allocation**: Memory is allocated for the object
/// 2. **Zero initialization**: All fields are set to default zero values (0, 0.0, false, null)
/// 3. **Constructor execution**: `<init>` runs with the following order:
///    a. Call to `super(...)` (recursively up to `Object.<init>`)
///    b. Instance field initializers (in textual order)
///    c. Instance initializer blocks (in textual order)
///    d. Constructor body
///
/// ### Field Shadowing
///
/// Each class initializes only its own declared fields:
/// - Subclass fields with the same name as superclass fields occupy different storage
/// - Inherited fields are initialized by the superclass constructor
/// - Field offsets are fixed at link time
///
/// ## Separation of Concerns
///
/// **Static and instance field initialization are completely separate**:
/// - Static fields: initialized via `<clinit>` during class initialization
/// - Instance fields: initialized via `<init>` during object construction
/// - `Unsafe.allocateInstance()`: allocates and zeroes memory but does NOT call constructors
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
pub struct Class {
    class_loader: Option<Weak<ClassLoader>>,
    name: JavaString,
    /// Cached lossy UTF-8 conversion of the class name for APIs requiring `&str`.
    name_str: String,
    /// Set only by an explicit hidden-class definition.
    hidden: bool,
    /// Set only by an explicit VM-anonymous class definition (`Unsafe.defineAnonymousClass`).
    anonymous: bool,
    dynamic_nest_host: OnceLock<Arc<Self>>,
    /// The base element class of an object array, including hidden-definition metadata.
    array_base_class: Option<Arc<Self>>,
    source_file: Option<String>,
    class_file: Arc<ClassFile<'static>>,
    /// Swapped atomically on `Instrumentation.{redefineClasses,retransformClasses}`.
    redefined_payload: ristretto_gc::sync::RwLock<Option<Arc<RedefinedClassPayload>>>,
    /// Monotonic redefinition version (`0` = never redefined, avoiding locks on the common path).
    redefinition_version: AtomicU64,
    /// Pre-retransformable classfile bytes preserved for `Instrumentation.retransformClasses`.
    retransform_base_bytes: ristretto_gc::sync::RwLock<Option<Arc<[u8]>>>,
    parent: RwLock<Option<Arc<Self>>>,
    /// Published after linking; ancestor slots are a stable prefix of descendant layouts.
    field_layout: OnceLock<InstanceLayout>,
    /// Fast-path single-VM cache mapping collector address -> registered Immix `TypeTable` ID.
    cached_collector: AtomicUsize,
    cached_type_id: AtomicU32,
    /// Cold fallback for classes shared across multiple collectors in tests.
    extra_type_ids: OnceLock<Mutex<Vec<(usize, u32)>>>,
    /// Verification is independent of linking and initialization.
    verification: OnceLock<std::result::Result<(), String>>,
    interfaces: RwLock<Vec<Arc<Self>>>,
    /// Static fields declared in this class.
    /// These are initialized during class initialization (`<clinit>`).
    /// Compile-time constants are initialized from `ConstantValue` attributes.
    static_fields: Vec<Arc<Field>>,
    /// Values for static fields.
    /// Initially set to default values (including compile-time constants from `ConstantValue`).
    /// Non-constant fields are assigned by `<clinit>`.
    static_values: Vec<Arc<StaticFieldStorage>>,
    /// Instance fields declared in this class (not inherited fields).
    /// These are initialized during object construction (`<init>`).
    /// Zero values are set during allocation; actual initialization happens in constructors.
    object_fields: Vec<Arc<Field>>,
    /// Methods declared in this class, stored in class file order to match JVM behavior.
    /// Using `IndexMap` to preserve insertion order, which is required for reflection APIs
    /// like `getDeclaredMethods()` to return methods in a consistent order.
    methods: IndexMap<String, Arc<Method>>,
    object: RwLock<Option<Value>>,
    protection_domain: RwLock<Option<Value>>,
    signers: RwLock<Option<Value>>,
    /// Live-object constant pool patches installed by `Unsafe.defineAnonymousClass`.
    constant_pool_patches: RwLock<Option<AHashMap<u16, Value>>>,
    /// Fast-path guard avoiding lock acquisition when no constant pool patches are installed.
    has_constant_pool_patches: AtomicBool,
    /// The initialization state of the class
    /// [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5).
    initialization_state: RwLock<InitializationState>,
    /// Publishes successful initialization to steady-state static field accesses and calls.
    initialized: AtomicBool,
    /// Notifier for threads waiting on initialization to complete.
    initialization_notify: Notify,
    /// The module this class belongs to.
    /// None means the class is in the unnamed module (classpath).
    /// This is set during class loading based on the class loader and module path.
    module_name: RwLock<Option<String>>,
    /// True if this class is `jdk/jfr/Event`, `jdk/internal/event/Event`, or any subclass thereof.
    jfr_event_hierarchy: AtomicBool,
    /// True if this class is a concrete (non-abstract, non-interface) JFR event subclass.
    jfr_event_class: AtomicBool,
    /// True if this JFR event subclass was excluded from instrumentation (e.g., overrode `commit`).
    jfr_excluded: AtomicBool,
    /// True once `JVM.retransformClasses` has installed JFR instrumentation bytecode.
    jfr_instrumented: AtomicBool,
}

impl Class {
    /// Create a new class from the given class file.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub fn from(
        class_loader: Option<Weak<ClassLoader>>,
        class_file: ClassFile<'static>,
    ) -> Result<Arc<Self>> {
        Self::from_shared(class_loader, Arc::new(class_file))
    }

    /// Share immutable classfile data; runtime class state remains private to this loader.
    pub(crate) fn from_shared(
        class_loader: Option<Weak<ClassLoader>>,
        class_file: Arc<ClassFile<'static>>,
    ) -> Result<Arc<Self>> {
        Self::from_definition(class_loader, class_file, false, false, None)
    }

    /// Construct a VM-generated array class with its resolved base element metadata.
    pub(crate) fn from_array(
        class_loader: Option<Weak<ClassLoader>>,
        class_file: ClassFile<'static>,
        array_base_class: Option<Arc<Self>>,
    ) -> Result<Arc<Self>> {
        let class = Self::from_definition(
            class_loader,
            Arc::new(class_file),
            false,
            false,
            array_base_class,
        )?;
        // Arrays have no class file or bytecode to verify. Their synthetic metadata
        // includes an array descriptor as the name and FINAL | ABSTRACT flags,
        // which are not valid for an ordinary class-file definition.
        let _ = class.verification.set(Ok(()));
        Ok(class)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "class construction wires fields, methods, and caches"
    )]
    fn from_definition(
        class_loader: Option<Weak<ClassLoader>>,
        mut class_file: Arc<ClassFile<'static>>,
        hidden: bool,
        anonymous: bool,
        array_base_class: Option<Arc<Self>>,
    ) -> Result<Arc<Self>> {
        let mut source_file = None;

        for attribute in &class_file.attributes {
            if let Attribute::SourceFile {
                source_file_index, ..
            } = attribute
            {
                let source_file_name = class_file.constant_pool.try_get_utf8(*source_file_index)?;
                source_file = Some(source_file_name.to_rust_string());
                break;
            }
        }

        // Resolve and decode the name once, including for ordinary and array
        // definitions that do not need any synthetic members.
        let name = JavaString::from(class_file.class_name()?);
        let name_str = name.to_str_lossy().into_owned();
        let jfr_base_hierarchy = crate::jfr::is_jfr_event_base(&name_str);
        match name_str.as_str() {
            "java/lang/invoke/MemberName" => {
                Self::add_synthetic_fields(
                    Arc::make_mut(&mut class_file),
                    &[("vmindex", "Ljava/lang/Object;")],
                )?;
            }
            crate::jfr::JDK_JFR_EVENT => {
                crate::jfr::strip_event_base_final_flags(Arc::make_mut(&mut class_file));
            }
            _ => {}
        }

        let mut static_fields = Vec::new();
        let mut static_values = Vec::new();
        let mut object_fields = Vec::new();
        let constant_pool = &class_file.constant_pool;
        for (index, class_field) in class_file.fields.iter().enumerate() {
            let index = u16::try_from(index)?;
            let field = Arc::new(Field::from(&class_file, index, class_field)?);
            if field.access_flags().contains(FieldAccessFlags::STATIC) {
                static_fields.push(field.clone());
                let value = field.default_static_value(constant_pool)?;
                let kind = FlatFieldKind::from_field_type(field.field_type());
                static_values.push(Arc::new(StaticFieldStorage::new(kind, value)));
            } else {
                object_fields.push(field);
            }
        }

        let mut methods = IndexMap::new();
        for index in 0..class_file.methods.len() {
            let method = Method::from_shared(&class_file, index)?;
            let signature = method.signature();
            methods.insert(signature, Arc::new(method));
        }

        match name_str.as_str() {
            "java/lang/invoke/DelegatingMethodHandle$Holder" => {
                Self::add_synthetic_methods(
                    Arc::make_mut(&mut class_file),
                    &mut methods,
                    &[
                        ("delegate", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                        ("reinvoke_L", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                    ],
                )?;
            }
            "java/lang/invoke/DirectMethodHandle$Holder" => {
                Self::add_synthetic_methods(
                    Arc::make_mut(&mut class_file),
                    &mut methods,
                    &[
                        ("getReference", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                        ("invokeInterface", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                        ("invokeSpecial", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                        ("invokeStatic", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                        ("invokeVirtual", "([Ljava/lang/Object;)Ljava/lang/Object;"),
                    ],
                )?;
            }
            "java/lang/invoke/Invokers$Holder" => {
                Self::add_synthetic_methods(
                    Arc::make_mut(&mut class_file),
                    &mut methods,
                    &[("invoker", "([Ljava/lang/Object;)Ljava/lang/Object;")],
                )?;
            }
            _ => {}
        }

        Ok(Arc::new(Self {
            class_loader,
            name,
            name_str,
            hidden,
            anonymous,
            array_base_class,
            source_file,
            class_file,
            redefined_payload: ristretto_gc::sync::RwLock::new(None),
            redefinition_version: AtomicU64::new(0),
            retransform_base_bytes: ristretto_gc::sync::RwLock::new(None),
            parent: RwLock::new(None),
            dynamic_nest_host: OnceLock::new(),
            field_layout: OnceLock::new(),
            cached_collector: AtomicUsize::new(0),
            cached_type_id: AtomicU32::new(0),
            extra_type_ids: OnceLock::new(),
            verification: OnceLock::new(),
            interfaces: RwLock::new(Vec::new()),
            static_fields,
            static_values,
            object_fields,
            methods,
            object: RwLock::new(None),
            protection_domain: RwLock::new(None),
            signers: RwLock::new(None),
            constant_pool_patches: RwLock::new(None),
            has_constant_pool_patches: AtomicBool::new(false),
            initialization_state: RwLock::new(InitializationState::NotInitialized),
            initialized: AtomicBool::new(false),
            initialization_notify: Notify::new(),
            module_name: RwLock::new(None),
            jfr_event_hierarchy: AtomicBool::new(jfr_base_hierarchy),
            jfr_event_class: AtomicBool::new(false),
            jfr_excluded: AtomicBool::new(false),
            jfr_instrumented: AtomicBool::new(false),
        }))
    }

    /// Creates a Class from a `ClassFile` with a custom name suffix.
    /// This is used for hidden classes which need unique names even though
    /// the class file contains a shared name.
    ///
    /// The name will be formatted as `{original_name}+0x{suffix:016x}` internally, so
    /// `Class::getName` can report `{binary_name}/0x{suffix:016x}` as required for hidden
    /// classes by JEP 371.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub fn from_hidden(
        class_loader: Option<Weak<ClassLoader>>,
        mut class_file: ClassFile<'static>,
        suffix: u64,
    ) -> Result<Arc<Self>> {
        let original_name = class_file.class_name()?.to_rust_string();
        let hidden_name = format!("{original_name}+0x{suffix:016x}");

        // Redirect the self-class entry while preserving the original UTF-8: string
        // literals and other metadata may share that entry with the class name.
        let hidden_name_index = class_file.constant_pool.add_utf8(&hidden_name)?;
        class_file
            .constant_pool
            .set(class_file.this_class, Constant::Class(hidden_name_index))?;

        Self::from_definition(class_loader, Arc::new(class_file), true, false, None)
    }

    /// Creates a VM-anonymous class (`Unsafe.defineAnonymousClass`) with a unique name suffix.
    ///
    /// Unlike [`Self::from_hidden`], `is_hidden()` remains `false`, while the internal name uses
    /// `{original_name}+0x{suffix:016x}` so package-name extraction stays identical to the host
    /// package and multiple definitions from identical bytes never collide.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub fn from_anonymous(
        class_loader: Option<Weak<ClassLoader>>,
        mut class_file: ClassFile<'static>,
        suffix: u64,
    ) -> Result<Arc<Self>> {
        let original_name = class_file.class_name()?.to_rust_string();
        let anonymous_name = format!("{original_name}+0x{suffix:016x}");

        let anonymous_name_index = class_file.constant_pool.add_utf8(&anonymous_name)?;
        class_file
            .constant_pool
            .set(class_file.this_class, Constant::Class(anonymous_name_index))?;

        Self::from_definition(class_loader, Arc::new(class_file), false, true, None)
    }

    /// Add synthetic fields for the class. Ensures no duplicates are added.
    fn add_synthetic_fields(
        class_file: &mut ClassFile<'static>,
        field_signatures: &[(&str, &str)],
    ) -> Result<()> {
        for (name, descriptor) in field_signatures {
            let constant_pool = &mut class_file.constant_pool;
            let name_index = constant_pool.add_utf8(name)?;
            let descriptor_index = constant_pool.add_utf8(descriptor)?;
            let field_type = FieldType::parse(descriptor)?;
            let field = ristretto_classfile::Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::SYNTHETIC,
                name_index,
                descriptor_index,
                field_type,
                attributes: vec![],
            };
            class_file.fields.push(field);
        }
        Ok(())
    }

    /// Add synthetic methods for the class.  This is used to add methods that are not present in
    /// the class file, but are required for the class to function correctly.
    fn add_synthetic_methods(
        class_file: &mut ClassFile<'static>,
        methods: &mut IndexMap<String, Arc<Method>>,
        method_signatures: &[(&str, &str)],
    ) -> Result<()> {
        for (name, descriptor) in method_signatures {
            let constant_pool = &mut class_file.constant_pool;
            let method_index =
                constant_pool.add_method_ref(class_file.this_class, name, descriptor)?;
            let (_class_index, name_and_type_index) =
                constant_pool.try_get_method_ref(method_index)?;
            let (name_index, descriptor_index) =
                constant_pool.try_get_name_and_type(*name_and_type_index)?;
            let access_flags = MethodAccessFlags::PRIVATE
                | MethodAccessFlags::STATIC
                | MethodAccessFlags::NATIVE
                | MethodAccessFlags::SYNTHETIC;
            let method = ristretto_classfile::Method {
                name_index: *name_index,
                descriptor_index: *descriptor_index,
                access_flags,
                attributes: vec![],
            };
            let method = Method::from(class_file, &method)?;
            methods.insert(method.signature(), Arc::new(method));
        }
        Ok(())
    }

    /// Get the class loader.
    ///
    /// # Errors
    ///
    /// if the weak reference cannot be upgraded.
    pub fn class_loader(&self) -> Result<Option<Arc<ClassLoader>>> {
        let Some(class_loader) = &self.class_loader else {
            return Ok(None);
        };
        let Some(class_loader) = class_loader.upgrade() else {
            return Err(InternalError(
                "Class loader is no longer available".to_string(),
            ));
        };
        Ok(Some(class_loader))
    }

    /// Get the class name as a string slice.
    ///
    /// Returns a cached lossy UTF-8 conversion of the class name.
    /// Supplementary Unicode characters (e.g. emoji) encoded as MUTF-8 surrogate
    /// pairs are replaced with U+FFFD rather than causing a panic.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name_str
    }

    /// Get the name returned by `Class::getName`.
    ///
    /// Normal classes use the binary name, that is, the internal name with `/` replaced by `.`.
    /// A hidden class keeps its original binary name and appends `/` plus the hidden suffix, for example `java.lang.String/0x000000000000002a`, as required by JEP 371.
    /// Object arrays preserve the public name of their base element class.
    #[must_use]
    pub fn public_name(&self) -> String {
        let name = self.name();
        let suffixed_component = self
            .array_base_class
            .as_ref()
            .is_some_and(|class| class.hidden || class.anonymous);
        if (self.hidden || self.anonymous || suffixed_component)
            && let Some((binary_name, suffix)) = name.rsplit_once("+0x")
        {
            let mut public_name = String::with_capacity(name.len());
            public_name.extend(binary_name.chars().map(|c| if c == '/' { '.' } else { c }));
            public_name.push_str("/0x");
            public_name.push_str(suffix);
            public_name
        } else {
            name.replace('/', ".")
        }
    }

    /// Get the class name as a `&JavaStr` reference.
    ///
    /// This provides zero-allocation access to the class name in MUTF-8 form,
    /// suitable for lookups and comparisons without UTF-8 conversion.
    #[must_use]
    pub fn java_name(&self) -> &JavaStr {
        &self.name
    }

    /// Get the package.
    #[must_use]
    pub fn package(&self) -> &str {
        let name = self.name();
        name.rsplit_once('/').map_or(name, |(package, _)| package)
    }

    /// Get the module name this class belongs to.
    ///
    /// Returns `None` if the class is in the unnamed module (classpath code).
    /// Returns `Some(module_name)` if the class is in a named module.
    ///
    /// # Errors
    ///
    /// Returns an error if the lock is poisoned.
    pub fn module_name(&self) -> Result<Option<String>> {
        let module_name = self
            .module_name
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(module_name.clone())
    }

    /// Set the module name for this class.
    ///
    /// This is typically called during class loading when the module is determined
    /// from the class loader hierarchy or module path configuration.
    ///
    /// # Arguments
    ///
    /// * `module` - The module name, or `None` for the unnamed module
    ///
    /// # Errors
    ///
    /// Returns an error if the lock is poisoned.
    pub fn set_module_name(&self, module: Option<String>) -> Result<()> {
        let mut module_name = self
            .module_name
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *module_name = module;
        Ok(())
    }

    /// Transform the class name to a descriptor.
    #[must_use]
    pub fn convert_to_descriptor(class_name: &str) -> String {
        match class_name {
            "boolean" => "Z".to_string(),
            "byte" => "B".to_string(),
            "char" => "C".to_string(),
            "double" => "D".to_string(),
            "float" => "F".to_string(),
            "int" => "I".to_string(),
            "long" => "J".to_string(),
            "short" => "S".to_string(),
            "void" => "V".to_string(),
            name => {
                let name = name.replace('.', "/");
                if name.starts_with('[') {
                    return name;
                }
                ["L", &name, ";"].concat()
            }
        }
    }

    /// Get the raw component name for an array class.
    /// For a 2D array `[[Ljava/lang/String;`, returns `[Ljava/lang/String;`.
    /// For a 1D array `[Ljava/lang/String;`, returns `java/lang/String`.
    #[must_use]
    pub fn array_component_type(&self) -> &str {
        // Strip exactly one leading '[' to get the component type descriptor
        let name = self.name();
        if let Some(component) = name.strip_prefix('[') {
            // For object arrays like "[Ljava/lang/String;", strip L and ; to get the class name
            // But for nested arrays like "[[Ljava/lang/String;", keep the '[' prefix
            if component.starts_with('L') && component.ends_with(';') && !component.starts_with('[')
            {
                // It's an object type like "Ljava/lang/String;"
                component
                    .strip_prefix('L')
                    .unwrap_or(component)
                    .strip_suffix(';')
                    .unwrap_or(component)
            } else {
                // It's a primitive type (e.g., "I") or nested array (e.g., "[Ljava/lang/String;")
                component
            }
        } else {
            // Not an array, return empty
            ""
        }
    }

    /// Get the component name for an array class.
    #[must_use]
    pub fn component_type(&self) -> Option<&str> {
        let component_type = match self.name().strip_prefix('[')? {
            "B" => "byte",
            "C" => "char",
            "D" => "double",
            "F" => "float",
            "I" => "int",
            "J" => "long",
            "S" => "short",
            "Z" => "boolean",
            _ => self.array_component_type(),
        };
        Some(component_type)
    }

    /// Get the resolved base element definition of an object array.
    #[must_use]
    pub fn array_base_class(&self) -> Option<&Arc<Self>> {
        self.array_base_class.as_ref()
    }

    /// Get the innermost base element type for a multidimensional array class.
    /// For `[[Ljava/lang/String;`, returns `java/lang/String`.
    /// For `[[[I`, returns `I`.
    /// For non-arrays, returns an empty string.
    #[must_use]
    pub fn array_base_element_type(&self) -> &str {
        let name = self.name();
        // Strip all leading '[' to get the innermost type descriptor
        let base = name.trim_start_matches('[');
        if base.is_empty() {
            return "";
        }
        // For object types like "Ljava/lang/String;", strip L and ; to get the class name
        if base.starts_with('L') && base.ends_with(';') {
            base.strip_prefix('L')
                .unwrap_or(base)
                .strip_suffix(';')
                .unwrap_or(base)
        } else {
            // It's a primitive type descriptor (e.g., "I", "Z", etc.)
            base
        }
    }

    /// Get the class source file name.
    #[must_use]
    pub fn source_file(&self) -> Option<&str> {
        self.source_file.as_deref()
    }

    /// Get the current initialization state of the class.
    ///
    /// # Errors
    ///
    /// if the state cannot be accessed due to a poisoned lock.
    pub fn initialization_state(&self) -> Result<InitializationState> {
        let state = self
            .initialization_state
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(state.clone())
    }

    /// Check if the class is initialized.
    ///
    /// # Errors
    ///
    /// if the state cannot be accessed due to a poisoned lock.
    #[inline]
    pub fn is_initialized(&self) -> Result<bool> {
        if self.initialized.load(Ordering::Acquire) {
            return Ok(true);
        }
        self.check_initialized()
    }

    #[cold]
    fn check_initialized(&self) -> Result<bool> {
        let state = self
            .initialization_state
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(matches!(*state, InitializationState::Initialized))
    }

    /// Attempt to begin initialization of this class.
    ///
    /// Returns the action the caller should take based on the current state. This implements the
    /// synchronization logic from
    /// [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5).
    ///
    /// # Arguments
    ///
    /// * `thread_id` - The ID of the thread attempting initialization
    ///
    /// # Errors
    ///
    /// if the state cannot be accessed due to a poisoned lock.
    pub fn begin_initialization(&self, thread_id: u64) -> Result<InitializationAction> {
        let mut state = self
            .initialization_state
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;

        match &*state {
            InitializationState::NotInitialized => {
                // Mark as being initialized by current thread
                *state = InitializationState::BeingInitialized { thread_id };
                Ok(InitializationAction::ShouldInitialize)
            }
            InitializationState::BeingInitialized {
                thread_id: init_thread_id,
            } => {
                if *init_thread_id == thread_id {
                    // Recursive initialization by the same thread is OK
                    Ok(InitializationAction::AlreadyInitializing)
                } else {
                    // Another thread is initializing
                    Ok(InitializationAction::WaitForInitialization)
                }
            }
            InitializationState::Initialized => Ok(InitializationAction::AlreadyInitialized),
            InitializationState::Failed { error } => Ok(InitializationAction::Failed {
                error: error.clone(),
            }),
        }
    }

    /// Mark the class as successfully initialized.
    ///
    /// This implements step 9 of
    /// [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5).
    ///
    /// # Errors
    ///
    /// if the state cannot be accessed due to a poisoned lock.
    pub fn complete_initialization(&self) -> Result<()> {
        let mut state = self
            .initialization_state
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *state = InitializationState::Initialized;
        self.initialized.store(true, Ordering::Release);
        // Notify all waiting threads
        self.initialization_notify.notify_waiters();
        Ok(())
    }

    /// Mark the class initialization as failed.
    ///
    /// This implements step 10 of
    /// [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5).
    ///
    /// # Arguments
    ///
    /// * `error` - The error message describing why initialization failed
    ///
    /// # Errors
    ///
    /// if the state cannot be accessed due to a poisoned lock.
    pub fn fail_initialization(&self, error: String) -> Result<()> {
        let mut state = self
            .initialization_state
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *state = InitializationState::Failed { error };
        self.initialized.store(false, Ordering::Release);
        // Notify all waiting threads
        self.initialization_notify.notify_waiters();
        Ok(())
    }

    /// Wait for initialization to complete.
    ///
    /// This is used when another thread is initializing the class and the current
    /// thread needs to wait for it to finish.
    pub async fn wait_for_initialization(&self) {
        self.initialization_notify.notified().await;
    }

    /// Determine if this class is an array
    #[must_use]
    pub fn is_array(&self) -> bool {
        self.name().starts_with('[')
    }

    /// Get the number of array dimensions
    #[must_use]
    pub fn array_dimensions(&self) -> usize {
        self.name().chars().filter(|&c| c == '[').count()
    }

    /// Determine if this class is an array
    #[must_use]
    pub fn is_interface(&self) -> bool {
        self.class_file
            .access_flags
            .contains(ClassAccessFlags::INTERFACE)
    }

    /// Determine if this class is a primitive
    #[must_use]
    pub fn is_primitive(&self) -> bool {
        matches!(
            self.name(),
            "boolean" | "byte" | "char" | "double" | "float" | "int" | "long" | "short" | "void"
        )
    }

    /// Determine if this class is an annotation
    #[must_use]
    pub fn is_annotation(&self) -> bool {
        self.class_file
            .access_flags
            .contains(ClassAccessFlags::ANNOTATION)
    }

    /// The nest inherited when the VM defined this class as a dynamic nestmate.
    #[must_use]
    pub fn dynamic_nest_host(&self) -> Option<&Arc<Self>> {
        self.dynamic_nest_host.get()
    }

    /// Set the host while defining a dynamic nestmate.
    ///
    /// # Errors
    /// Returns an error if a host was already installed.
    pub fn set_dynamic_nest_host(&self, host: Arc<Self>) -> Result<()> {
        self.dynamic_nest_host
            .set(host)
            .map_err(|_| InternalError(format!("Nest host already set for {}", self.name())))
    }

    /// Determine if this class is a hidden class.
    ///
    /// Hidden classes are created via `Class::from_hidden` and have unique names with a suffix in the format `{original_name}+0x{suffix:016x}`. They cannot be found by name lookups and are typically used for dynamically generated code like lambda expressions. `Class::getName` reports the JEP 371 form `{binary_name}/0x{suffix:016x}`.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// Get the class file.
    #[must_use]
    pub fn class_file(&self) -> &ClassFile<'static> {
        &self.class_file
    }

    /// Get the latest `Arc<ClassFile>` for this class, reflecting any `Instrumentation`
    /// redefinition.
    #[must_use]
    pub fn current_class_file(&self) -> Arc<ClassFile<'static>> {
        if self.redefinition_version.load(Ordering::Acquire) == 0 {
            return Arc::clone(&self.class_file);
        }
        self.redefined_payload.read().as_ref().map_or_else(
            || Arc::clone(&self.class_file),
            |p| Arc::clone(&p.class_file),
        )
    }

    /// Get the latest source file name for this class, reflecting any redefinition.
    #[must_use]
    pub fn current_source_file(&self) -> Option<String> {
        if self.redefinition_version.load(Ordering::Acquire) == 0 {
            return self.source_file.clone();
        }
        self.redefined_payload
            .read()
            .as_ref()
            .map_or_else(|| self.source_file.clone(), |p| p.source_file.clone())
    }

    /// Get the monotonic redefinition version (`0` if never redefined).
    #[must_use]
    pub fn redefinition_version(&self) -> u64 {
        self.redefinition_version.load(Ordering::Acquire)
    }

    /// Get the base class file bytes retained for `Instrumentation.retransformClasses`.
    #[must_use]
    pub fn retransform_base_bytes(&self) -> Option<Arc<[u8]>> {
        self.retransform_base_bytes.read().clone()
    }

    /// Set the base class file bytes retained for `Instrumentation.retransformClasses`.
    pub fn set_retransform_base_bytes(&self, bytes: Option<Arc<[u8]>>) {
        *self.retransform_base_bytes.write() = bytes;
    }

    /// Apply load-time JFR preparation metadata to this class.
    pub fn apply_jfr_preparation(&self, prep: &crate::jfr::JfrPreparation) {
        if prep.is_event_hierarchy {
            self.jfr_event_hierarchy.store(true, Ordering::Release);
        }
        if prep.is_event_class {
            self.jfr_event_class.store(true, Ordering::Release);
        }
        if prep.is_excluded {
            self.jfr_excluded.store(true, Ordering::Release);
        }
        if let Some(base_bytes) = &prep.retransform_base_bytes {
            self.set_retransform_base_bytes(Some(Arc::clone(base_bytes)));
        }
    }

    /// Returns `true` if this class is `jdk/jfr/Event`, `jdk/internal/event/Event`, or a subclass.
    #[must_use]
    pub fn is_jfr_event_hierarchy(&self) -> bool {
        self.jfr_event_hierarchy.load(Ordering::Acquire)
    }

    /// Returns `true` if this class is a concrete JFR event subclass.
    #[must_use]
    pub fn is_jfr_event_class(&self) -> bool {
        self.jfr_event_class.load(Ordering::Acquire)
    }

    /// Returns `true` if this JFR event subclass is excluded from instrumentation.
    #[must_use]
    pub fn is_jfr_excluded(&self) -> bool {
        self.jfr_excluded.load(Ordering::Acquire)
    }

    /// Returns `true` if `JVM.retransformClasses` has instrumented this class.
    #[must_use]
    pub fn is_jfr_instrumented(&self) -> bool {
        self.jfr_instrumented.load(Ordering::Acquire)
    }

    /// Marks whether this class has been instrumented by JFR.
    pub fn set_jfr_instrumented(&self, instrumented: bool) {
        self.jfr_instrumented.store(instrumented, Ordering::Release);
    }

    /// Validate that `new_class_file` preserves schema compatibility with this class for
    /// `Instrumentation.redefineClasses` / `retransformClasses`.
    ///
    /// # Errors
    /// Returns an error describing the incompatible schema change if the class name, modifiers,
    /// hierarchy, fields, or method signatures changed.
    #[expect(
        clippy::too_many_lines,
        reason = "JVMS/JVMTI redefinition schema validation checks class, hierarchy, fields, and methods in one pass"
    )]
    pub fn validate_redefinition(
        &self,
        new_class_file: &ClassFile<'static>,
    ) -> std::result::Result<(), String> {
        let current = self.current_class_file();
        let old_name = current.class_name().map_err(|e| e.to_string())?;
        let new_name = new_class_file.class_name().map_err(|e| e.to_string())?;
        if old_name != new_name {
            return Err(format!("class name changed from {old_name} to {new_name}"));
        }
        let schema_class_flags = ClassAccessFlags::PUBLIC
            | ClassAccessFlags::FINAL
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT
            | ClassAccessFlags::ANNOTATION
            | ClassAccessFlags::ENUM;
        if (current.access_flags & schema_class_flags)
            != (new_class_file.access_flags & schema_class_flags)
        {
            return Err(format!("class modifiers changed for {old_name}"));
        }
        let old_super = if current.super_class == 0 {
            None
        } else {
            Some(
                current
                    .constant_pool
                    .try_get_class(current.super_class)
                    .map_err(|e| e.to_string())?,
            )
        };
        let new_super = if new_class_file.super_class == 0 {
            None
        } else {
            Some(
                new_class_file
                    .constant_pool
                    .try_get_class(new_class_file.super_class)
                    .map_err(|e| e.to_string())?,
            )
        };
        if old_super != new_super {
            return Err(format!("superclass changed for {old_name}"));
        }
        let old_ifaces: std::result::Result<Vec<_>, _> = current
            .interfaces
            .iter()
            .map(|&idx| current.constant_pool.try_get_class(idx))
            .collect();
        let new_ifaces: std::result::Result<Vec<_>, _> = new_class_file
            .interfaces
            .iter()
            .map(|&idx| new_class_file.constant_pool.try_get_class(idx))
            .collect();
        if old_ifaces.map_err(|e| e.to_string())? != new_ifaces.map_err(|e| e.to_string())? {
            return Err(format!("interfaces changed for {old_name}"));
        }
        if current.fields.len() != new_class_file.fields.len() {
            return Err(format!("field count changed for {old_name}"));
        }
        for (old_field, new_field) in current.fields.iter().zip(new_class_file.fields.iter()) {
            let old_field_name = current
                .constant_pool
                .try_get_utf8(old_field.name_index)
                .map_err(|e| e.to_string())?;
            let new_field_name = new_class_file
                .constant_pool
                .try_get_utf8(new_field.name_index)
                .map_err(|e| e.to_string())?;
            let old_field_desc = current
                .constant_pool
                .try_get_utf8(old_field.descriptor_index)
                .map_err(|e| e.to_string())?;
            let new_field_desc = new_class_file
                .constant_pool
                .try_get_utf8(new_field.descriptor_index)
                .map_err(|e| e.to_string())?;
            if old_field_name != new_field_name
                || old_field_desc != new_field_desc
                || old_field.access_flags != new_field.access_flags
            {
                return Err(format!(
                    "field schema changed for {old_name}.{old_field_name}:{old_field_desc}"
                ));
            }
        }
        if current.methods.len() != new_class_file.methods.len() {
            return Err(format!("method count changed for {old_name}"));
        }
        let mut old_sigs: Vec<(String, String, MethodAccessFlags)> =
            Vec::with_capacity(current.methods.len());
        for old_m in &current.methods {
            let name = current
                .constant_pool
                .try_get_utf8(old_m.name_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            let desc = current
                .constant_pool
                .try_get_utf8(old_m.descriptor_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            old_sigs.push((name, desc, old_m.access_flags));
        }
        let mut new_sigs: Vec<(String, String, MethodAccessFlags)> =
            Vec::with_capacity(new_class_file.methods.len());
        for new_m in &new_class_file.methods {
            let name = new_class_file
                .constant_pool
                .try_get_utf8(new_m.name_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            let desc = new_class_file
                .constant_pool
                .try_get_utf8(new_m.descriptor_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            new_sigs.push((name, desc, new_m.access_flags));
        }
        old_sigs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        new_sigs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let schema_method_flags = MethodAccessFlags::PUBLIC
            | MethodAccessFlags::PRIVATE
            | MethodAccessFlags::PROTECTED
            | MethodAccessFlags::STATIC
            | MethodAccessFlags::FINAL
            | MethodAccessFlags::NATIVE
            | MethodAccessFlags::ABSTRACT;
        for ((on, od, of), (nn, nd, nf)) in old_sigs.iter().zip(new_sigs.iter()) {
            if on != nn || od != nd || (*of & schema_method_flags) != (*nf & schema_method_flags) {
                return Err(format!("method schema changed for {old_name}.{on}{od}"));
            }
        }
        Ok(())
    }

    /// Atomically install a validated replacement `ClassFile` payload on this `Class`, preserving
    /// `Arc<Class>` identity, static storage, instance layout, and active EMCP frames.
    ///
    /// # Errors
    /// Returns an error if method metadata cannot be built from `new_class_file`.
    pub fn apply_redefinition(
        &self,
        mut new_class_file: ClassFile<'static>,
        new_retransform_base_bytes: Option<Arc<[u8]>>,
    ) -> Result<u64> {
        if new_class_file.code_source_url.is_none() {
            new_class_file
                .code_source_url
                .clone_from(&self.class_file.code_source_url);
        }
        let source_file = new_class_file.attributes.iter().find_map(|attribute| {
            if let Attribute::SourceFile {
                source_file_index, ..
            } = attribute
            {
                new_class_file
                    .constant_pool
                    .try_get_utf8(*source_file_index)
                    .ok()
                    .map(JavaStr::to_rust_string)
            } else {
                None
            }
        });
        let class_file = Arc::new(new_class_file);
        let mut methods = IndexMap::with_capacity(class_file.methods.len());
        for index in 0..class_file.methods.len() {
            let method = Arc::new(Method::from_shared(&class_file, index)?);
            let signature = [method.name(), method.descriptor()].concat();
            methods.insert(signature, method);
        }
        let mut payload_guard = self.redefined_payload.write();
        let next_version = self.redefinition_version.load(Ordering::Acquire) + 1;
        *payload_guard = Some(Arc::new(RedefinedClassPayload {
            version: next_version,
            class_file,
            methods,
            source_file,
        }));
        self.redefinition_version
            .store(next_version, Ordering::Release);
        drop(payload_guard);
        if let Some(base_bytes) = new_retransform_base_bytes {
            *self.retransform_base_bytes.write() = Some(base_bytes);
        }
        Ok(next_version)
    }

    /// Get the parent class.
    ///
    /// # Errors
    ///
    /// if the parent class cannot be accessed due to a poisoned lock.
    pub fn parent(&self) -> Result<Option<Arc<Self>>> {
        let parent_guard = self
            .parent
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        match parent_guard.as_ref() {
            Some(parent) => Ok(Some(parent.clone())),
            None => Ok(None),
        }
    }

    /// Set the parent class.
    ///
    /// # Errors
    ///
    /// if the parent class cannot be set due to a poisoned lock.
    pub fn set_parent(&self, parent: Option<Arc<Self>>) -> Result<()> {
        let mut parent_guard = self
            .parent
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if self.is_linked() {
            let same = match (&*parent_guard, &parent) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            };
            if !same {
                return Err(InternalError(
                    ["Cannot change superclass of linked ", self.name()].concat(),
                ));
            }
        }
        *parent_guard = parent;
        Ok(())
    }

    /// Get the class interfaces.
    ///
    /// # Errors
    ///
    /// if the interfaces cannot be accessed due to a poisoned lock.
    pub fn interfaces(&self) -> Result<Vec<Arc<Self>>> {
        let parent_guard = self
            .interfaces
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        let interfaces = parent_guard.clone();
        Ok(interfaces)
    }

    /// Set the class interfaces.
    ///
    /// # Errors
    ///
    /// if the interfaces cannot be set due to a poisoned lock.
    pub fn set_interfaces(&self, interfaces: Vec<Arc<Self>>) -> Result<()> {
        let mut interfaces_guard = self
            .interfaces
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if self.is_linked()
            && (interfaces_guard.len() != interfaces.len()
                || !interfaces_guard
                    .iter()
                    .zip(&interfaces)
                    .all(|(a, b)| Arc::ptr_eq(a, b)))
        {
            return Err(InternalError(
                ["Cannot change interfaces of linked ", self.name()].concat(),
            ));
        }
        *interfaces_guard = interfaces;
        Ok(())
    }

    /// Get the constant pool
    #[must_use]
    pub fn constant_pool(&self) -> &ConstantPool<'static> {
        &self.class_file.constant_pool
    }

    /// Get a mutable constant pool
    pub fn constant_pool_mut(&mut self) -> &mut ConstantPool<'static> {
        self.verification.take();
        &mut Arc::make_mut(&mut self.class_file).constant_pool
    }

    /// Verify this definition once, retaining both success and failure.
    /// The VM must apply its verification policy before calling this method.
    pub fn verify_cached(&self) -> &std::result::Result<(), String> {
        self.verification
            .get_or_init(|| self.class_file.verify().map_err(|error| error.to_string()))
    }

    /// Verify this definition once using the provided verification closure,
    /// retaining both success and failure.
    pub fn verify_cached_with<F>(&self, verify: F) -> &std::result::Result<(), String>
    where
        F: FnOnce() -> std::result::Result<(), String>,
    {
        self.verification.get_or_init(verify)
    }

    /// Whether bytecode verification has already been executed for this class.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.verification.get().is_some()
    }

    /// Whether the superclass, interfaces and field layout have been finalized.
    #[must_use]
    pub fn is_linked(&self) -> bool {
        self.field_layout.get().is_some()
    }

    /// Finalize the inherited instance layout after linking all ancestors and interfaces.
    /// Subsequent attempts to change the hierarchy are rejected; identical links are allowed.
    ///
    /// # Errors
    /// Returns an error if dependencies are not linked or a hierarchy lock is poisoned.
    pub fn finalize_field_layout(&self) -> Result<()> {
        // Use the same locks as the setters, so publishing and hierarchy mutation cannot race.
        let parent = self
            .parent
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        let interfaces = self
            .interfaces
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if self.is_linked() {
            return Ok(());
        }
        if (self.class_file.super_class != 0 && parent.is_none())
            || interfaces.len() != self.class_file.interfaces.len()
            || interfaces.iter().any(|class| !class.is_linked())
        {
            return Err(InternalError(
                ["Incomplete links for ", self.name()].concat(),
            ));
        }
        let parent_layout = parent
            .as_ref()
            .map(|parent| {
                parent
                    .field_layout
                    .get()
                    .ok_or_else(|| InternalError(["Unlinked parent of ", self.name()].concat()))
            })
            .transpose()?;
        let mut fields = parent_layout.map_or_else(Vec::new, |layout| layout.fields.to_vec());
        fields.extend(self.object_fields.iter().cloned());
        let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
            pack_class_fields(parent_layout, &self.object_fields);
        let reference_kind = self.declared_reference_kind().or_else(|| {
            let layout = parent_layout?;
            layout.reference_kind
        });
        // Resolve the declaring class once. A subclass may declare a strong field with
        // the same name and descriptor, while its inherited slot stays at the same offset.
        // Standalone synthetic reference classes without a `java/lang/ref/Reference` parent
        // also bind their own declared `referent`/`discovered`/`queue` fields.
        let parent_ref_fields = parent_layout.and_then(|layout| layout.reference_fields.clone());
        let reference_fields = if self.name() == "java/lang/ref/Reference"
            || (parent_ref_fields.is_none() && self.declared_reference_kind().is_some())
        {
            use JavaReferenceField::{Discovered, Queue, Referent};
            let inherited = fields.len() - self.object_fields.len();
            let slot = |member: JavaReferenceField| {
                member
                    .declared_index(&self.object_fields)
                    .map(|index| inherited + index)
            };
            Some(Arc::new(ReferenceSlots {
                referent: slot(Referent),
                discovered: slot(Discovered),
                queue: slot(Queue),
            }))
        } else {
            parent_ref_fields
        };
        let referent_byte_offset = reference_fields
            .as_deref()
            .and_then(|slots| slots.referent)
            .and_then(|slot| slot_offsets.get(slot).copied());
        let _ = self.field_layout.set(InstanceLayout {
            fields: fields.into_boxed_slice(),
            slot_offsets: slot_offsets.into_boxed_slice(),
            slot_kinds: slot_kinds.into_boxed_slice(),
            ref_offsets: ref_offsets.into_boxed_slice(),
            raw_instance_end,
            instance_size,
            reference_kind,
            reference_fields,
            referent_byte_offset,
        });
        Ok(())
    }

    /// Borrow the packed flat instance layout of a linked class, or compute it for unlinked classes.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    pub fn instance_layout(&self) -> Result<Cow<'_, InstanceLayout>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(Cow::Borrowed(layout));
        }
        // Build unlinked hierarchy from root down so field offsets still preserve superclass prefix.
        let mut chain = Vec::new();
        let mut cur = self.parent()?;
        while let Some(class) = cur {
            chain.push(class.clone());
            cur = class.parent()?;
        }
        chain.reverse();
        let mut fields = Vec::new();
        let mut layout: Option<InstanceLayout> = None;
        let mut ref_kind = None;
        let mut ref_fields: Option<Arc<ReferenceSlots>> = None;
        for ancestor in &chain {
            let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
                pack_class_fields(layout.as_ref(), ancestor.object_fields());
            let inherited = fields.len();
            fields.extend(ancestor.object_fields().iter().cloned());
            if let Some(k) = ancestor.declared_reference_kind() {
                ref_kind = Some(k);
            }
            if ancestor.name() == "java/lang/ref/Reference" {
                use JavaReferenceField::{Discovered, Queue, Referent};
                let slot = |member: JavaReferenceField| {
                    member
                        .declared_index(ancestor.object_fields())
                        .map(|index| inherited + index)
                };
                ref_fields = Some(Arc::new(ReferenceSlots {
                    referent: slot(Referent),
                    discovered: slot(Discovered),
                    queue: slot(Queue),
                }));
            }
            let referent_byte_offset = ref_fields
                .as_deref()
                .and_then(|s| s.referent)
                .and_then(|s| slot_offsets.get(s).copied());
            layout = Some(InstanceLayout {
                fields: fields.clone().into_boxed_slice(),
                slot_offsets: slot_offsets.into_boxed_slice(),
                slot_kinds: slot_kinds.into_boxed_slice(),
                ref_offsets: ref_offsets.into_boxed_slice(),
                raw_instance_end,
                instance_size,
                reference_kind: ref_kind,
                reference_fields: ref_fields.clone(),
                referent_byte_offset,
            });
        }
        let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
            pack_class_fields(layout.as_ref(), &self.object_fields);
        let inherited = fields.len();
        fields.extend(self.object_fields.iter().cloned());
        if let Some(k) = self.declared_reference_kind() {
            ref_kind = Some(k);
        }
        if self.name() == "java/lang/ref/Reference"
            || (ref_fields.is_none() && self.declared_reference_kind().is_some())
        {
            use JavaReferenceField::{Discovered, Queue, Referent};
            let slot = |member: JavaReferenceField| {
                member
                    .declared_index(&self.object_fields)
                    .map(|index| inherited + index)
            };
            ref_fields = Some(Arc::new(ReferenceSlots {
                referent: slot(Referent),
                discovered: slot(Discovered),
                queue: slot(Queue),
            }));
        }
        let referent_byte_offset = ref_fields
            .as_deref()
            .and_then(|s| s.referent)
            .and_then(|s| slot_offsets.get(s).copied());
        Ok(Cow::Owned(InstanceLayout {
            fields: fields.into_boxed_slice(),
            slot_offsets: slot_offsets.into_boxed_slice(),
            slot_kinds: slot_kinds.into_boxed_slice(),
            ref_offsets: ref_offsets.into_boxed_slice(),
            raw_instance_end,
            instance_size,
            reference_kind: ref_kind,
            reference_fields: ref_fields,
            referent_byte_offset,
        }))
    }

    /// Returns the total 16-byte-aligned allocation size in bytes for an instance of this class.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn instance_size(&self) -> Result<usize> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.instance_size as usize);
        }
        Ok(self.instance_layout()?.instance_size as usize)
    }

    /// Returns `(byte_offset, field_kind)` for instance field slot `slot`.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of range or a hierarchy lock is poisoned.
    #[inline]
    pub fn field_byte_offset(&self, slot: usize) -> Result<(u32, FlatFieldKind)> {
        let layout = self.instance_layout()?;
        let offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        Ok((offset, kind))
    }

    /// Returns true if this class subclasses `java.lang.ref.Reference`.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn is_reference_class(&self) -> Result<bool> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.reference_kind.is_some());
        }
        Ok(self.instance_layout()?.reference_kind.is_some())
    }

    /// Returns the flat byte offset of `java.lang.ref.Reference.referent` if applicable.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn referent_byte_offset(&self) -> Result<Option<u32>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.referent_byte_offset);
        }
        Ok(self.instance_layout()?.referent_byte_offset)
    }

    /// Returns (and lazily registers) this class's lock-free `TypeTable` ID in `collector`.
    ///
    /// Primitive arrays use fixed constants `1..=8`; reference arrays and instance classes
    /// register once per `(Class, GarbageCollector)` pair with a 2-instruction single-VM cache.
    ///
    /// # Errors
    /// Returns an error if layout inspection fails.
    #[inline]
    pub fn gc_type_id(self: &Arc<Self>, collector: &GarbageCollector) -> Result<u32> {
        if self.is_array() {
            match self.name() {
                "[Z" => return Ok(TYPE_ID_BOOLEAN_ARRAY),
                "[B" => return Ok(TYPE_ID_BYTE_ARRAY),
                "[C" => return Ok(TYPE_ID_CHAR_ARRAY),
                "[S" => return Ok(TYPE_ID_SHORT_ARRAY),
                "[I" => return Ok(TYPE_ID_INT_ARRAY),
                "[J" => return Ok(TYPE_ID_LONG_ARRAY),
                "[F" => return Ok(TYPE_ID_FLOAT_ARRAY),
                "[D" => return Ok(TYPE_ID_DOUBLE_ARRAY),
                _ => {}
            }
        }
        let gc_addr = std::ptr::from_ref(collector) as usize;
        if self.cached_collector.load(Ordering::Acquire) == gc_addr {
            return Ok(self.cached_type_id.load(Ordering::Relaxed));
        }
        self.register_gc_type_id_slow(collector, gc_addr)
    }

    #[cold]
    fn register_gc_type_id_slow(
        self: &Arc<Self>,
        collector: &GarbageCollector,
        gc_addr: usize,
    ) -> Result<u32> {
        let map = self.extra_type_ids.get_or_init(|| Mutex::new(Vec::new()));
        let mut entries = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &(addr, id) in entries.iter() {
            if addr == gc_addr {
                return Ok(id);
            }
        }
        let klass_token = Arc::as_ptr(self) as usize;
        let klass_owner: Arc<dyn std::any::Any + Send + Sync> = self.clone();
        let descriptor = if self.is_array() {
            TypeDescriptor {
                kind: FlatObjectKind::ReferenceArray,
                instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
                ref_offsets: Box::new([]),
                reference_kind: None,
                referent_offset: 0,
                klass_token,
                klass_owner: Some(klass_owner),
            }
        } else {
            let layout = self.instance_layout()?;
            TypeDescriptor {
                kind: FlatObjectKind::Instance,
                instance_size: layout.instance_size,
                ref_offsets: layout.ref_offsets.clone(),
                reference_kind: layout.referent_byte_offset.and(layout.reference_kind),
                referent_offset: layout.referent_byte_offset.unwrap_or(0),
                klass_token,
                klass_owner: Some(klass_owner),
            }
        };
        let id = collector.register_type(descriptor);
        collector.register_heap_owner(self);
        entries.push((gc_addr, id));
        if self.cached_collector.load(Ordering::Relaxed) == 0 {
            self.cached_type_id.store(id, Ordering::Relaxed);
            let _ = self.cached_collector.compare_exchange(
                0,
                gc_addr,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
        Ok(id)
    }

    /// Borrow the immutable layout of a linked class. Unlinked standalone classes retain the
    /// historical behavior of rebuilding their layout, allowing callers to finish their links.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    pub fn object_field_layout(&self) -> Result<Cow<'_, [Arc<Field>]>> {
        if let Some(fields) = self.field_layout.get() {
            return Ok(Cow::Borrowed(&fields.fields));
        }
        Ok(Cow::Owned(self.build_object_fields()?))
    }

    /// Return the slot declared by java.lang.ref.Reference in this linked class hierarchy.
    ///
    /// # Errors
    /// Returns an error for an unlinked receiver or a missing or mistyped declaration.
    pub fn java_reference_field_slot(&self, member: JavaReferenceField) -> Result<usize> {
        self.field_layout
            .get()
            .and_then(|layout| layout.reference_fields.as_deref())
            .and_then(|fields| match member {
                JavaReferenceField::Referent => fields.referent,
                JavaReferenceField::Discovered => fields.discovered,
                JavaReferenceField::Queue => fields.queue,
            })
            .ok_or_else(|| member.missing())
    }

    pub(crate) fn conditional_referent_slot(&self, fields: &[Arc<Field>]) -> Result<Option<usize>> {
        let member = JavaReferenceField::Referent;
        if let Some(layout) = self.field_layout.get() {
            if layout.reference_fields.is_some() {
                return self.java_reference_field_slot(member).map(Some);
            }
        } else {
            // Unlinked clients may have a mutable ancestor chain. Match the declaration
            // against this object's captured field metadata before using its slot.
            let mut ancestor = self.parent()?;
            while let Some(class) = ancestor {
                if class.name() == "java/lang/ref/Reference" {
                    let declared = member
                        .declared_index(&class.object_fields)
                        .and_then(|index| class.object_fields.get(index))
                        .ok_or_else(|| member.missing())?;
                    return fields
                        .iter()
                        .position(|field| Arc::ptr_eq(field, declared))
                        .map(Some)
                        .ok_or_else(|| member.missing());
                }
                ancestor = class.parent()?;
            }
        }
        // Standalone conditional classes can supply their own referent without a JDK base.
        Ok(member.declared_index(fields))
    }

    fn declared_reference_kind(&self) -> Option<ReferenceKind> {
        match self.name() {
            "java/lang/ref/SoftReference" => Some(ReferenceKind::Soft),
            "java/lang/ref/WeakReference" => Some(ReferenceKind::Weak),
            "java/lang/ref/FinalReference" => Some(ReferenceKind::Final),
            "java/lang/ref/PhantomReference"
                if self.class_file.version <= ristretto_classfile::JAVA_8 =>
            {
                Some(ReferenceKind::PhantomRetained)
            }
            "java/lang/ref/PhantomReference" => Some(ReferenceKind::Phantom),
            _ => None,
        }
    }

    pub(crate) fn reference_kind(self: &Arc<Self>) -> Result<Option<ReferenceKind>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.reference_kind);
        }
        // Standalone classes can still change parent until their layout is published.
        let mut ancestor = Some(self.clone());
        while let Some(current) = ancestor {
            if let Some(kind) = current.declared_reference_kind() {
                return Ok(Some(kind));
            }
            ancestor = current.parent()?;
        }
        Ok(None)
    }

    /// Get the storage slot for an already resolved field in its declaring class.
    ///
    /// # Errors
    /// Returns an error if the field is missing from the layout.
    pub fn field_storage_slot(&self, field: &Arc<Field>) -> Result<usize> {
        let fields = if field.access_flags().contains(FieldAccessFlags::STATIC) {
            Cow::Borrowed(self.static_fields())
        } else {
            self.object_field_layout()?
        };
        fields
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, field))
            .ok_or_else(|| FieldNotFound {
                class_name: self.name().to_owned(),
                field_name: field.name().to_owned(),
            })
    }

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

    fn build_object_fields(&self) -> Result<Vec<Arc<Field>>> {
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
    fn field_names(&self) -> Result<Vec<String>> {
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
        let object_guard = self
            .object
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        match object_guard.as_ref() {
            Some(object) => Ok(Some(object.clone())),
            None => Ok(None),
        }
    }

    /// Set the object for the class.
    ///
    /// # Errors
    ///
    /// if the object cannot be set due to a poisoned lock.
    pub fn set_object(&self, object: Option<Value>) -> Result<()> {
        let mut object_guard = self
            .object
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *object_guard = object;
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
        let mut object_guard = self
            .object
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if let Some(existing) = object_guard.as_ref() {
            Ok(existing.clone())
        } else {
            *object_guard = Some(object.clone());
            Ok(object)
        }
    }

    /// Get the `ProtectionDomain` associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be accessed due to a poisoned lock.
    pub fn protection_domain(&self) -> Result<Option<Value>> {
        let guard = self
            .protection_domain
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(guard.clone())
    }

    /// Set the `ProtectionDomain` associated with the class.
    ///
    /// # Errors
    ///
    /// if the protection domain cannot be set due to a poisoned lock.
    pub fn set_protection_domain(&self, protection_domain: Option<Value>) -> Result<()> {
        let mut guard = self
            .protection_domain
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *guard = protection_domain;
        Ok(())
    }

    /// Get the signers array (`Object[]`) associated with the class, if any.
    ///
    /// # Errors
    ///
    /// if the signers cannot be accessed due to a poisoned lock.
    pub fn signers(&self) -> Result<Option<Value>> {
        let guard = self
            .signers
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(guard.clone())
    }

    /// Set the signers array (`Object[]`) associated with the class.
    ///
    /// # Errors
    ///
    /// if the signers cannot be set due to a poisoned lock.
    pub fn set_signers(&self, signers: Option<Value>) -> Result<()> {
        let mut guard = self
            .signers
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *guard = signers;
        Ok(())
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
        let guard = self
            .constant_pool_patches
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(guard
            .as_ref()
            .and_then(|patches| patches.get(&index).cloned()))
    }

    /// Install live-object constant pool patches for an anonymous class.
    ///
    /// # Errors
    ///
    /// if the constant pool patches cannot be stored due to a poisoned lock.
    pub fn set_constant_pool_patches(&self, patches: AHashMap<u16, Value>) -> Result<()> {
        let mut guard = self
            .constant_pool_patches
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if patches.is_empty() {
            *guard = None;
            self.has_constant_pool_patches
                .store(false, Ordering::Release);
        } else {
            *guard = Some(patches);
            self.has_constant_pool_patches
                .store(true, Ordering::Release);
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

impl Display for Class {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl Eq for Class {}

impl Hash for Class {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name().hash(state);
    }
}

impl PartialEq for Class {
    fn eq(&self, other: &Self) -> bool {
        // Optimization for the case where the two classes are the same instance.
        if std::ptr::eq(self, other) {
            return true;
        }

        // TODO: This is a very basic equality check. It should be extended to include static_values
        let (Ok(self_parent), Ok(other_parent)) = (self.parent.read(), other.parent.read()) else {
            return false;
        };
        let (Ok(self_interfaces), Ok(other_interfaces)) =
            (self.interfaces.read(), other.interfaces.read())
        else {
            return false;
        };
        let (Ok(self_object), Ok(other_object)) = (self.object.read(), other.object.read()) else {
            return false;
        };

        self.name() == other.name()
            && self.source_file == other.source_file
            && self.class_file == other.class_file
            && *self_parent == *other_parent
            && *self_interfaces == *other_interfaces
            && self.static_fields == other.static_fields
            && self.object_fields == other.object_fields
            && self.methods == other.methods
            && *self_object == *other_object
    }
}

impl ristretto_gc::HeapOwner for Class {
    fn release_heap_roots(&self) {
        for value in &self.static_values {
            let mut value = value
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*value, Value::Object(_)) {
                *value = Value::Object(None);
            }
        }
        *self
            .object
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .protection_domain
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .signers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.has_constant_pool_patches
            .store(false, Ordering::Release);
        *self
            .constant_pool_patches
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[cfg(test)]
mod layout_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::IllegalAccessError;
    use crate::{ClassPath, Error, Result, runtime};
    use ristretto_classfile::{BaseType, FieldType};
    use std::path::PathBuf;

    async fn load_class(class: &str) -> Result<Arc<Class>> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        class_loader.load(JavaStr::try_from_str(class)?).await
    }

    async fn object_class() -> Result<Arc<Class>> {
        load_class("java.lang.Object").await
    }

    async fn string_class() -> Result<Arc<Class>> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let string_class = class_loader
            .load(JavaStr::try_from_str("java.lang.String")?)
            .await?;

        let object_class = object_class().await?;
        string_class.set_parent(Some(object_class))?;

        let serializable_class = serializable_class().await?;
        string_class.set_interfaces(vec![serializable_class])?;

        Ok(string_class)
    }

    async fn static_class() -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::new();
        let class_name_index = constant_pool.add_class("StaticTest")?;

        let static_field_index =
            constant_pool.add_field_ref(class_name_index, "staticField", "I")?;
        let (_class_index, name_and_type_index) =
            constant_pool.try_get_field_ref(static_field_index)?;
        let (name_index, descriptor_index) =
            constant_pool.try_get_name_and_type(*name_and_type_index)?;
        let static_field = ristretto_classfile::Field {
            name_index: *name_index,
            descriptor_index: *descriptor_index,
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![],
        };

        let static_final_field_index =
            constant_pool.add_field_ref(class_name_index, "staticFinalField", "I")?;
        let (_class_index, name_and_type_index) =
            constant_pool.try_get_field_ref(static_final_field_index)?;
        let (name_index, descriptor_index) =
            constant_pool.try_get_name_and_type(*name_and_type_index)?;
        let static_final_field = ristretto_classfile::Field {
            name_index: *name_index,
            descriptor_index: *descriptor_index,
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![],
        };

        let class_file = ClassFile {
            constant_pool,
            this_class: class_name_index,
            access_flags: ClassAccessFlags::PUBLIC,
            fields: vec![static_field, static_final_field],
            ..Default::default()
        };
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let class_loader = Arc::new(class_loader);
        let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        class_loader.register(class.clone()).await?;
        Ok(class)
    }

    async fn serializable_class() -> Result<Arc<Class>> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        class_loader
            .load(JavaStr::try_from_str("java.io.Serializable")?)
            .await
    }

    async fn simple_class() -> Result<Arc<Class>> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_directory = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_directory]);
        let class_loader = ClassLoader::new("test", class_path);
        let class_name = "Simple";
        class_loader.load(JavaStr::try_from_str(class_name)?).await
    }

    #[tokio::test]
    async fn test_new() -> Result<()> {
        let class = string_class().await?;
        assert_eq!("java/lang/String", class.name());
        assert_eq!("java/lang", class.package());
        assert_eq!(None, class.component_type());
        assert_eq!(0, class.array_dimensions());
        assert!(!class.is_array());
        Ok(())
    }

    #[test]
    fn test_convert_to_descriptor() {
        assert_eq!("Z", Class::convert_to_descriptor("boolean"));
        assert_eq!("B", Class::convert_to_descriptor("byte"));
        assert_eq!("C", Class::convert_to_descriptor("char"));
        assert_eq!("D", Class::convert_to_descriptor("double"));
        assert_eq!("F", Class::convert_to_descriptor("float"));
        assert_eq!("I", Class::convert_to_descriptor("int"));
        assert_eq!("J", Class::convert_to_descriptor("long"));
        assert_eq!("S", Class::convert_to_descriptor("short"));
        assert_eq!("V", Class::convert_to_descriptor("void"));
        assert_eq!(
            "Ljava/lang/String;",
            Class::convert_to_descriptor("java.lang.String")
        );
        assert_eq!(
            "Ljava/lang/String;",
            Class::convert_to_descriptor("java/lang/String")
        );
        assert_eq!(
            "[Ljava/lang/String;",
            Class::convert_to_descriptor("[Ljava/lang/String;")
        );
        assert_eq!("[Z", Class::convert_to_descriptor("[Z"));
        assert_eq!("[B", Class::convert_to_descriptor("[B"));
        assert_eq!("[C", Class::convert_to_descriptor("[C"));
        assert_eq!("[D", Class::convert_to_descriptor("[D"));
        assert_eq!("[F", Class::convert_to_descriptor("[F"));
        assert_eq!("[I", Class::convert_to_descriptor("[I"));
        assert_eq!("[J", Class::convert_to_descriptor("[J"));
        assert_eq!("[S", Class::convert_to_descriptor("[S"));
        assert_eq!("[V", Class::convert_to_descriptor("[V"));
    }

    #[tokio::test]
    async fn test_new_array_boolean() -> Result<()> {
        let class = load_class("[Z").await?;
        assert_eq!("[Z", class.name());
        assert_eq!(Some("boolean"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_byte() -> Result<()> {
        let class = load_class("[B").await?;
        assert_eq!("[B", class.name());
        assert_eq!(Some("byte"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_char() -> Result<()> {
        let class = load_class("[C").await?;
        assert_eq!("[C", class.name());
        assert_eq!(Some("char"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_double() -> Result<()> {
        let class = load_class("[D").await?;
        assert_eq!("[D", class.name());
        assert_eq!(Some("double"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_float() -> Result<()> {
        let class = load_class("[F").await?;
        assert_eq!("[F", class.name());
        assert_eq!(Some("float"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_int() -> Result<()> {
        let class = load_class("[I").await?;
        assert_eq!("[I", class.name());
        assert_eq!(Some("int"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_long() -> Result<()> {
        let class = load_class("[J").await?;
        assert_eq!("[J", class.name());
        assert_eq!(Some("long"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_short() -> Result<()> {
        let class = load_class("[S").await?;
        assert_eq!("[S", class.name());
        assert_eq!(Some("short"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_string() -> Result<()> {
        let class = load_class("[Ljava/lang/String;").await?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(Some("java/lang/String"), class.component_type());
        assert_eq!(1, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_new_array_multiple_dimensions() -> Result<()> {
        let class = load_class("[[[[[B").await?;
        assert_eq!("[[[[[B", class.name());
        assert_eq!(Some("[[[[B"), class.component_type());
        assert_eq!(5, class.array_dimensions());
        assert!(class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_element_type_primitive() -> Result<()> {
        let class = load_class("[[[[[I").await?;
        assert_eq!("I", class.array_base_element_type());
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_element_type_object() -> Result<()> {
        let class = load_class("[[Ljava/lang/String;").await?;
        assert_eq!("java/lang/String", class.array_base_element_type());
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_element_type_single_dimension() -> Result<()> {
        let class = load_class("[B").await?;
        assert_eq!("B", class.array_base_element_type());
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_element_type_non_array() -> Result<()> {
        let class = string_class().await?;
        assert_eq!("java/lang/String", class.array_base_element_type());
        Ok(())
    }

    #[tokio::test]
    async fn test_source_file() -> Result<()> {
        let class = string_class().await?;
        assert_eq!(Some("String.java"), class.source_file());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_array() -> Result<()> {
        let string_class = string_class().await?;
        assert!(!string_class.is_array());
        let int_array_class = load_class("[I").await?;
        assert!(int_array_class.is_array());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_interface() -> Result<()> {
        let string_class = string_class().await?;
        assert!(!string_class.is_interface());
        let serializable_class = serializable_class().await?;
        assert!(serializable_class.is_interface());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_primitive() -> Result<()> {
        let string_class = string_class().await?;
        assert!(!string_class.is_primitive());
        let int_class = load_class("int").await?;
        assert!(int_class.is_primitive());
        Ok(())
    }

    #[test]
    fn test_shared_definitions_keep_runtime_state_and_mutation_isolated() -> Result<()> {
        let mut definition = ClassFile::default();
        definition.this_class = definition.constant_pool.add_class("SharedDefinition")?;
        let field_name = definition.constant_pool.add_utf8("counter")?;
        let int_descriptor = definition.constant_pool.add_utf8("I")?;
        definition.fields.push(ristretto_classfile::Field {
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            name_index: field_name,
            descriptor_index: int_descriptor,
            field_type: FieldType::parse("I")?,
            attributes: vec![],
        });
        let method_name = definition.constant_pool.add_utf8("test")?;
        let method_descriptor = definition.constant_pool.add_utf8("()V")?;
        definition.methods.push(ristretto_classfile::Method {
            name_index: method_name,
            descriptor_index: method_descriptor,
            attributes: vec![Attribute::Code {
                name_index: 0,
                max_stack: 0,
                max_locals: 0,
                code: vec![ristretto_classfile::attributes::Instruction::Return],
                exception_table: vec![],
                attributes: vec![],
            }],
            ..Default::default()
        });
        let definition = Arc::new(definition);
        let mut first = Class::from_shared(None, definition.clone())?;
        let second = Class::from_shared(None, definition.clone())?;
        assert!(!Arc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(&first.class_file, &definition));
        assert!(Arc::ptr_eq(&second.class_file, &definition));
        let method = first.try_get_method("test", "()V")?;
        let source_method = definition.methods.first().expect("method definition");
        assert!(std::ptr::eq(method.definition(), source_method));
        first.set_static_value("counter", Value::Int(9))?;
        assert_eq!(second.static_value("counter")?, Value::Int(0));
        let original_length = definition.constant_pool.len();
        Arc::get_mut(&mut first)
            .expect("unique runtime class")
            .constant_pool_mut()
            .add_integer(42)?;
        assert_eq!(definition.constant_pool.len(), original_length);
        assert_eq!(second.constant_pool().len(), original_length);
        assert_eq!(first.constant_pool().len(), original_length + 1);
        assert!(std::ptr::eq(method.definition(), source_method));
        Ok(())
    }

    #[tokio::test]
    async fn test_class_file() -> Result<()> {
        let class = string_class().await?;
        let class_file = class.class_file();
        assert_eq!("java/lang/String", class_file.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_parent() -> Result<()> {
        let string_class = string_class().await?;
        let parent = string_class
            .parent()?
            .ok_or_else(|| Error::ClassNotFound("java.lang.Object".to_string()))?;
        assert_eq!("java/lang/Object", parent.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_interfaces() -> Result<()> {
        let string_class = string_class().await?;
        let serializable_class = serializable_class().await?;
        let interfaces = string_class.interfaces()?;
        assert!(interfaces.contains(&serializable_class));
        Ok(())
    }

    #[tokio::test]
    async fn test_constant_pool() -> Result<()> {
        let class = load_class("[Z").await?;
        let constant_pool = class.constant_pool();
        assert!(!constant_pool.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn test_constant_pool_mut() -> Result<()> {
        let mut class = load_class("[Z").await?;
        let class = Arc::get_mut(&mut class).expect("class");
        let constant_pool = class.constant_pool_mut();
        let index = constant_pool.add_string("foo")?;
        assert!(index > 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_fields() -> Result<()> {
        let class = string_class().await?;
        let fields = class.declared_fields();
        assert_eq!(11, fields.len());
        Ok(())
    }

    #[tokio::test]
    async fn test_field() -> Result<()> {
        let class = string_class().await?;
        let result = class.declared_field("value");
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_field_not_found() -> Result<()> {
        let class = string_class().await?;
        let result = class.declared_field("foo");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_field("serialVersionUID");
        assert!(result.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_not_found() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_field("foo");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_found_but_not_static() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_field("value");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "value"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_value() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_value("serialVersionUID")?.as_i64()?;
        assert_eq!(result, -6_849_794_470_754_667_710);
        Ok(())
    }

    #[tokio::test]
    async fn test_static_value_not_found() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_value("foo");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_value_found_but_not_static() -> Result<()> {
        let class = string_class().await?;
        let result = class.static_value("value");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "value"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value() -> Result<()> {
        let class = static_class().await?;
        class.set_static_value("staticField", Value::Int(42))?;
        let value = class.static_value("staticField")?.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_final() -> Result<()> {
        let class = string_class().await?;
        let _result = class.set_static_value("staticFinalField", Value::Int(42));
        // TODO: Check that final fields that are already set throw an error
        // assert!(matches!(
        //     result,
        //     Err(IllegalAccessError(message))
        //     if message == "staticFinalField"
        // ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_invalid_type() -> Result<()> {
        let class = static_class().await?;
        let result = class.set_static_value("staticField", Value::Object(None));
        assert!(matches!(
            result,
            Err(IllegalAccessError(message))
            if message == "Invalid value for int field"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_not_found() -> Result<()> {
        let class = static_class().await?;
        let result = class.set_static_value("foo", Value::Object(None));
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_found_but_not_static() -> Result<()> {
        let class = string_class().await?;
        let result = class.set_static_value("value", Value::Object(None));
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "value"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_unchecked() -> Result<()> {
        let class = static_class().await?;
        class.set_static_value_unchecked("staticField", Value::Int(42))?;
        let value = class.static_value("staticField")?.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_unchecked_final() -> Result<()> {
        let class = static_class().await?;
        class.set_static_value_unchecked("staticFinalField", Value::Int(42))?;
        let value = class.static_value("staticFinalField")?.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_unchecked_invalid_type() -> Result<()> {
        let class = static_class().await?;
        class.set_static_value_unchecked("staticField", Value::Int(42))?;
        let value = class.static_value("staticField")?.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_unchecked_not_found() -> Result<()> {
        let class = static_class().await?;
        let result = class.set_static_value_unchecked("foo", Value::Object(None));
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_static_value_unchecked_found_but_not_static() -> Result<()> {
        let class = string_class().await?;
        let result = class.set_static_value_unchecked("value", Value::Object(None));
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "value"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_object_fields() -> Result<()> {
        let class = string_class().await?;
        let fields = class.object_fields();
        let expected_names = ["value", "coder", "hash", "hashIsZero"];
        assert_eq!(fields.len(), expected_names.len());
        for (i, field) in fields.iter().enumerate() {
            assert_eq!(expected_names[i], field.name());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_all_object_fields() -> Result<()> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let abstract_string_builder_class = class_loader
            .load(JavaStr::try_from_str("java.lang.AbstractStringBuilder")?)
            .await?;
        let class = class_loader
            .load(JavaStr::try_from_str("java.lang.StringBuilder")?)
            .await?;
        class.set_parent(Some(abstract_string_builder_class))?;
        let fields = class.all_object_fields()?;
        let expected_names = ["value", "coder", "maybeLatin1", "count"];
        assert_eq!(fields.len(), expected_names.len());
        for (i, field) in fields.iter().enumerate() {
            assert_eq!(expected_names[i], field.name());
        }
        Ok(())
    }

    #[test]
    fn test_all_object_fields_inheritance_order_and_offsets() -> Result<()> {
        fn class_with_fields(name: &str, names: &[&str]) -> Result<Arc<Class>> {
            let mut constant_pool = ConstantPool::new();
            let this_class = constant_pool.add_class(name)?;
            let descriptor_index = constant_pool.add_utf8("I")?;
            let mut fields = Vec::new();
            for name in names {
                fields.push(ristretto_classfile::Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: constant_pool.add_utf8(name)?,
                    descriptor_index,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                });
            }
            Class::from(
                None,
                ClassFile {
                    constant_pool,
                    this_class,
                    fields,
                    ..Default::default()
                },
            )
        }

        let root = class_with_fields("Root", &["rootFirst", "shared"])?;
        let empty = class_with_fields("Empty", &[])?;
        empty.set_parent(Some(root.clone()))?;
        let middle = class_with_fields("Middle", &["middleFirst", "shared"])?;
        middle.set_parent(Some(empty))?;
        let leaf = class_with_fields("Leaf", &["leafFirst", "leafLast"])?;
        leaf.set_parent(Some(middle.clone()))?;

        let fields = leaf.all_object_fields()?;
        let names: Vec<_> = fields.iter().map(|field| field.name()).collect();
        assert_eq!(
            names,
            [
                "rootFirst",
                "shared",
                "middleFirst",
                "shared",
                "leafFirst",
                "leafLast"
            ]
        );
        assert_eq!(leaf.object_field_offset("shared")?, 3);
        assert_eq!(leaf.object_field_offset("leafLast")?, 5);

        let mut object = crate::Object::new(leaf)?;
        object.set_value(1usize, Value::Int(11))?;
        object.set_value(3usize, Value::Int(33))?;
        object.set_value("leafLast", Value::Int(55))?;
        assert_eq!(object.value_in_class(&root, "shared")?, Value::Int(11));
        assert_eq!(object.value_in_class(&middle, "shared")?, Value::Int(33));
        assert_eq!(object.value("shared")?, Value::Int(33));
        assert_eq!(object.value(5usize)?, Value::Int(55));
        Ok(())
    }

    #[tokio::test]
    async fn test_field_names() -> Result<()> {
        let class = string_class().await?;
        let field_names = class.field_names()?;
        assert!(field_names.contains(&"value".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_field_offset() -> Result<()> {
        let class = string_class().await?;
        let offset = class.field_offset("value")?;
        assert_eq!(0, offset);
        Ok(())
    }

    #[tokio::test]
    async fn test_field_offset_not_found() -> Result<()> {
        let class = string_class().await?;
        let result = class.field_offset("foo");
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == "foo"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_field_name() -> Result<()> {
        let class = string_class().await?;
        let name = class.field_name(0)?;
        assert_eq!("value", name);
        Ok(())
    }

    #[tokio::test]
    async fn test_field_name_not_found() -> Result<()> {
        let class = string_class().await?;
        let result = class.field_name(usize::MAX);
        assert!(matches!(
            result,
            Err(FieldNotFound { class_name, field_name })
            if class.name() == class_name && field_name == usize::MAX.to_string()
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_class_initializer() -> Result<()> {
        let class = string_class().await?;
        let method = class.class_initializer().expect("class initializer");
        assert_eq!(CLASS_INITIALIZER_NAME, method.name());
        assert_eq!("()V", method.descriptor());
        Ok(())
    }

    #[tokio::test]
    async fn test_object_initializer() -> Result<()> {
        let class = string_class().await?;
        let method = class
            .object_initializer("()V")
            .expect("instant initializer");
        assert_eq!(CONSTRUCTOR_NAME, method.name());
        assert_eq!("()V", method.descriptor());
        Ok(())
    }

    #[tokio::test]
    async fn test_main_method() -> Result<()> {
        let class = simple_class().await?;
        let method = class.main_method().expect("method");
        assert_eq!("main", method.name());
        assert_eq!("([Ljava/lang/String;)V", method.descriptor());
        Ok(())
    }

    #[tokio::test]
    async fn test_method() -> Result<()> {
        let class = string_class().await?;
        let name = "isEmpty";
        let descriptor = "()Z";
        let method = class.method(name, descriptor).expect("method");
        assert_eq!(name, method.name());
        assert_eq!(descriptor, method.descriptor());
        Ok(())
    }

    #[tokio::test]
    async fn test_method_polymorphic() -> Result<()> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let class = class_loader
            .load(JavaStr::try_from_str("java.lang.invoke.MethodHandle")?)
            .await?;
        let name = "linkToStatic";
        let descriptor = "(Ljava/lang/invoke/MemberName;)Ljava/lang/Object;";
        let method = class.method(name, descriptor).expect("method");
        assert_eq!(name, method.name());
        assert_eq!(
            "([Ljava/lang/Object;)Ljava/lang/Object;",
            method.descriptor()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_method_not_found() -> Result<()> {
        let class = string_class().await?;
        let method = class.method("foo", "()V");
        assert!(method.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_try_get_method() -> Result<()> {
        let class = string_class().await?;
        let name = "isEmpty";
        let descriptor = "()Z";
        let method = class.try_get_method(name, descriptor)?;
        assert_eq!(name, method.name());
        assert_eq!(descriptor, method.descriptor());
        Ok(())
    }

    #[tokio::test]
    async fn test_try_get_method_not_found() -> Result<()> {
        let class = string_class().await?;
        let name = "foo";
        let descriptor = "()V";
        let result = class.try_get_method(name, descriptor);
        assert!(matches!(
            result,
            Err(MethodNotFound {
                class_name,
                method_name,
                method_descriptor,
            }) if class.name() == class_name
                && method_name == "foo"
                && method_descriptor == "()V"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_object_not_is_subclass_of_object() -> Result<()> {
        let object_class = object_class().await?;
        assert!(!object_class.is_subclass_of(&object_class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_string_is_subclass_of_object() -> Result<()> {
        let string_class = string_class().await?;
        let parent = string_class.parent()?.expect("linked superclass");
        assert!(string_class.is_subclass_of(&parent)?);
        let unrelated = Class::from(None, parent.class_file().clone())?;
        assert!(!string_class.is_subclass_of(&unrelated)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_object_not_subclass_of_string() -> Result<()> {
        let string_class = string_class().await?;
        let object_class = object_class().await?;
        assert!(!object_class.is_subclass_of(&string_class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_to_string() -> Result<()> {
        let class = string_class().await?;
        assert_eq!("java/lang/String", class.to_string());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_annotation() -> Result<()> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let class = class_loader
            .load(JavaStr::try_from_str("java.lang.Override")?)
            .await?;
        assert!(class.is_annotation());
        Ok(())
    }

    #[tokio::test]
    async fn test_regular_class_is_not_hidden() -> Result<()> {
        let class = string_class().await?;
        assert!(!class.is_hidden());
        assert_eq!(class.public_name(), "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_from_hidden_creates_hidden_class() -> Result<()> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let class = class_loader
            .load(JavaStr::try_from_str("java.lang.String")?)
            .await?;

        // Get the class file to create a hidden class from it
        let class_file = class.class_file().clone();

        // Create a hidden class with suffix 42
        let hidden_class = Class::from_hidden(None, class_file, 42)?;

        // Verify it's marked as hidden
        assert!(hidden_class.is_hidden());

        // Verify the internal form and the JEP 371 public form
        assert_eq!(hidden_class.name(), "java/lang/String+0x000000000000002a");
        assert_eq!(
            hidden_class.public_name(),
            "java.lang.String/0x000000000000002a"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_from_hidden_unique_names() -> Result<()> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        let class = class_loader
            .load(JavaStr::try_from_str("java.lang.String")?)
            .await?;

        // Create two hidden classes with different suffixes
        let class_file1 = class.class_file().clone();
        let class_file2 = class.class_file().clone();

        let hidden_class1 = Class::from_hidden(None, class_file1, 1)?;
        let hidden_class2 = Class::from_hidden(None, class_file2, 2)?;

        // Verify they have different names
        assert_ne!(hidden_class1.name(), hidden_class2.name());

        // Both should be hidden
        assert!(hidden_class1.is_hidden());
        assert!(hidden_class2.is_hidden());
        Ok(())
    }

    #[test]
    fn test_from_hidden_preserves_shared_name_utf8() -> Result<()> {
        let mut constant_pool = ConstantPool::new();
        let name_index = constant_pool.add_utf8("Generated")?;
        let this_class = constant_pool.add_class("Generated")?;
        let literal = constant_pool.add_string("Generated")?;
        let class_file = ClassFile {
            constant_pool,
            this_class,
            ..Default::default()
        };
        let hidden = Class::from_hidden(None, class_file, 42)?;
        let pool = hidden.constant_pool();
        assert_eq!(pool.try_get_utf8(name_index)?, "Generated");
        assert_eq!(pool.try_get_string(literal)?, "Generated");
        assert_eq!(pool.try_get_class(this_class)?, hidden.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_state_default() -> Result<()> {
        let class = string_class().await?;
        let state = class.initialization_state()?;
        assert_eq!(state, InitializationState::NotInitialized);
        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_state_machine_basic() -> Result<()> {
        let class = string_class().await?;
        let thread_id = 1u64;

        // Initially not initialized
        assert!(!class.is_initialized()?);

        // Begin initialization should return ShouldInitialize
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::ShouldInitialize);

        // State should be BeingInitialized
        let state = class.initialization_state()?;
        assert_eq!(
            state,
            InitializationState::BeingInitialized { thread_id: 1 }
        );

        // Complete initialization
        class.complete_initialization()?;

        // State should be Initialized
        assert!(class.is_initialized()?);
        let state = class.initialization_state()?;
        assert_eq!(state, InitializationState::Initialized);

        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_already_initialized() -> Result<()> {
        let class = string_class().await?;
        let thread_id = 1u64;

        // Initialize the class
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::ShouldInitialize);
        class.complete_initialization()?;

        // Second attempt should return AlreadyInitialized
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::AlreadyInitialized);

        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_same_thread_reentrant() -> Result<()> {
        let class = string_class().await?;
        let thread_id = 1u64;

        // Begin initialization
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::ShouldInitialize);

        // Same thread tries again (reentrancy); should return AlreadyInitializing
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::AlreadyInitializing);

        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_different_thread_should_wait() -> Result<()> {
        let class = string_class().await?;
        let thread_id_1 = 1u64;
        let thread_id_2 = 2u64;

        // Thread 1 begins initialization
        let action = class.begin_initialization(thread_id_1)?;
        assert_eq!(action, InitializationAction::ShouldInitialize);

        // Thread 2 tries to initialize; should return WaitForInitialization
        let action = class.begin_initialization(thread_id_2)?;
        assert_eq!(action, InitializationAction::WaitForInitialization);

        Ok(())
    }

    #[tokio::test]
    async fn test_initialization_failure_caching() -> Result<()> {
        let class = string_class().await?;
        let thread_id = 1u64;

        // Begin initialization
        let action = class.begin_initialization(thread_id)?;
        assert_eq!(action, InitializationAction::ShouldInitialize);

        // Fail initialization
        class.fail_initialization("Test error".to_string())?;

        // State should be Failed
        let state = class.initialization_state()?;
        assert_eq!(
            state,
            InitializationState::Failed {
                error: "Test error".to_string()
            }
        );

        // Second attempt should return Failed
        let action = class.begin_initialization(thread_id)?;
        assert!(matches!(action, InitializationAction::Failed { .. }));

        // Third attempt by a different thread should also return Failed
        let action = class.begin_initialization(2)?;
        assert!(matches!(action, InitializationAction::Failed { .. }));

        Ok(())
    }

    #[test]
    fn test_set_static_value_narrows_subword_integers() -> Result<()> {
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("SubwordStatics")?;
        let mut fields = Vec::new();
        for (name, descriptor) in [("z", "Z"), ("b", "B"), ("c", "C"), ("s", "S")] {
            let name_index = pool.add_utf8(name)?;
            let descriptor_index = pool.add_utf8(descriptor)?;
            fields.push(ristretto_classfile::Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index,
                descriptor_index,
                field_type: FieldType::parse(descriptor)?,
                attributes: Vec::new(),
            });
        }
        let class = Class::from(
            None,
            ClassFile {
                constant_pool: pool,
                this_class,
                fields,
                ..Default::default()
            },
        )?;
        class.set_static_value("z", Value::Int(2))?;
        assert_eq!(class.static_value("z")?, Value::Int(0));
        class.set_static_value("z", Value::Int(3))?;
        assert_eq!(class.static_value("z")?, Value::Int(1));
        class.set_static_value("b", Value::Int(0x12ff))?;
        assert_eq!(class.static_value("b")?, Value::Int(-1));
        class.set_static_value("c", Value::Int(-1))?;
        assert_eq!(class.static_value("c")?, Value::Int(0xffff));
        class.set_static_value("s", Value::Int(0x1_8001))?;
        assert_eq!(class.static_value("s")?, Value::Int(-32767));
        Ok(())
    }
}
