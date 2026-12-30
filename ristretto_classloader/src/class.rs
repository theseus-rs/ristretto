use crate::Error::{InternalError, PoisonedLock};
use crate::class::layout::SubtypeDisplay;
use crate::{ClassHeapValue, ClassLoader, Field, GcObjectWeak, Method, Result};
use ahash::{AHashMap, RandomState};
use indexmap::{Equivalent, IndexSet};
use portable_atomic::AtomicU64;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::verifiers::bytecode::ErrorClass;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, FieldAccessFlags, FieldType, JavaStr,
    JavaString, MethodAccessFlags,
};
use ristretto_gc::ObjectHeader;
use std::fmt::Display;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use tokio::sync::Notify;

/// Wrapper storing an `Arc<Method>` keyed by `(name, descriptor)` inside an `IndexSet`,
/// eliminating per-method signature `String` allocations on both class construction and lookup.
#[derive(Clone, Debug)]
pub(super) struct MethodEntry(pub(super) Arc<Method>);

impl PartialEq for MethodEntry {
    fn eq(&self, other: &Self) -> bool {
        self.0.name() == other.0.name() && self.0.descriptor() == other.0.descriptor()
    }
}

impl Eq for MethodEntry {}

impl Hash for MethodEntry {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.name().hash(state);
        self.0.descriptor().hash(state);
    }
}

/// Borrowed `(name, descriptor)` lookup key matching [`MethodEntry`]'s `Hash`/`Eq` without
/// allocating a concatenated signature string.
pub(super) struct MethodLookup<'a>(pub(super) &'a str, pub(super) &'a str);

impl Hash for MethodLookup<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
    }
}

impl Equivalent<MethodEntry> for MethodLookup<'_> {
    fn equivalent(&self, key: &MethodEntry) -> bool {
        self.0 == key.0.name() && self.1 == key.0.descriptor()
    }
}

pub(super) type MethodSet = IndexSet<MethodEntry, RandomState>;
type ExtraTypeIds = Mutex<Vec<(usize, u32)>>;
type ConstantPoolPatches = RwLock<Option<AHashMap<u16, ClassHeapValue>>>;

/// Shared fixed-seed `AHash` state reused across class `MethodSet` tables to avoid re-seeding or
/// `OnceLock` overhead on every loaded class (keys are JVM classfile method signatures).
#[inline]
pub(super) fn method_set_hasher() -> RandomState {
    RandomState::with_seeds(
        0x517c_c1b7_2722_0a95,
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
        0x94d0_49bb_1331_11eb,
    )
}

mod layout;
mod members;
mod method_resolution;
mod polymorphic;
mod redefinition;

pub use layout::{
    FlatFieldKind, InstanceLayout, JavaReferenceField, StaticFieldReadGuard, StaticFieldStorage,
    StaticFieldWriteGuard,
};
pub use method_resolution::{MethodResolutionError, ResolvedMethod};
pub use polymorphic::POLYMORPHIC_METHODS;
use redefinition::RedefinedClassPayload;

/// Cached class verification failure preserving its JVMS error classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationFailure {
    /// JVMS error class to throw when linking fails verification.
    pub error_class: ErrorClass,
    /// Diagnostic detail message.
    pub message: String,
}

impl VerificationFailure {
    /// Create a new cached verification failure.
    #[must_use]
    pub fn new(error_class: ErrorClass, message: impl Into<String>) -> Self {
        Self {
            error_class,
            message: message.into(),
        }
    }

    /// Classify a bytecode verifier error into a cached verification failure.
    #[must_use]
    pub fn from_verify_error(error: &ristretto_classfile::verifiers::VerifyError) -> Self {
        Self {
            error_class: ErrorClass::classify(error),
            message: error.to_string(),
        }
    }
}

impl Display for VerificationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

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
#[expect(
    clippy::struct_field_names,
    clippy::struct_excessive_bools,
    reason = "distinct immutable class classification flags"
)]
#[derive(Debug)]
pub struct Class {
    class_loader: Option<Weak<ClassLoader>>,
    name: JavaString,
    /// Cached lossy UTF-8 conversion of the class name for APIs requiring `&str`.
    name_str: String,
    /// Set only by an explicit hidden-class definition.
    hidden: bool,
    /// Set for hidden classes defined with `ClassOption.STRONG` (JEP 371 `STRONG_LOADER_LINK`).
    strong_loader_link: bool,
    /// True for weak hidden classes (and arrays whose base component is a weak hidden class)
    /// that can unload independently while their defining loader remains live.
    weak_hidden: bool,
    /// True if this class (or its defining loader) is eligible for JLS §12.7 / JEP 371 unloading.
    unloadable: bool,
    /// Set only by an explicit VM-anonymous class definition (`Unsafe.defineAnonymousClass`).
    anonymous: bool,
    /// Precomputed classification: `true` for standard JDK/platform packages (`java/`, `jdk/`, etc.).
    jdk_class: bool,
    /// Precomputed classification: `true` for `jdk/internal/vm/vector/VectorSupport`.
    vector_support: bool,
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
    field_layout: OnceLock<Arc<InstanceLayout>>,
    /// Frozen O(1) Cohen primary display + flattened transitive superinterface set (published on link).
    /// Boxed to keep `Class` compact during cold class construction.
    subtype_display: OnceLock<Box<SubtypeDisplay>>,
    /// Fast-path single-VM cache mapping collector address -> registered Immix `TypeTable` ID.
    cached_collector: AtomicUsize,
    cached_type_id: AtomicU32,
    /// Monotonic 1-based load sequence assigned by the defining `ClassLoader` for CDS ordering.
    load_sequence: AtomicU32,
    /// Cold fallback for classes shared across multiple collectors in tests.
    /// Boxed to keep `Class` compact during cold class construction.
    extra_type_ids: OnceLock<Box<ExtraTypeIds>>,
    /// Set to `true` once this class or any subclass registers a GC `TypeDescriptor` while
    /// unlinked, freezing the ancestor superclass chain so registered flat layouts never drift.
    layout_frozen: AtomicBool,
    /// Verification is independent of linking and initialization.
    verification: OnceLock<std::result::Result<(), VerificationFailure>>,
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
    /// True if this class declares at least one non-static `final` field (requires a JLS §17.5
    /// freeze fence on normal return from `<init>`).
    has_final_instance_fields: bool,
    /// True if this class declares at least one non-static, non-private `final` method.
    has_final_instance_methods: bool,
    /// True if this class (excluding `java/lang/Object`) declares a non-empty instance
    /// `finalize()V` override.
    declares_finalizer: bool,
    /// True if this class/interface declares at least one non-abstract, non-static method.
    has_default_methods: bool,
    /// True if this class file carries a `PermittedSubclasses` attribute (sealed type).
    is_sealed: bool,
    /// 64-bit 2-hash Bloom filter of non-static, non-private `final` method names declared here.
    final_methods_bloom: u64,
    /// Cumulative Bloom filter of `final_methods_bloom` across this class and all superclasses
    /// (populated once linked in `finalize_field_layout`).
    inherited_final_methods_bloom: AtomicU64,
    /// Estimated method bytecode + header metadata footprint for VM metaspace accounting.
    estimated_method_bytes: u64,
    /// True once verified that this class and every transitive superclass/superinterface share
    /// the exact same defining class loader (enabling O(1) `enforce_overriding_loading_constraints`).
    homogeneous_loader_hierarchy: AtomicBool,
    /// Methods declared in this class, stored in class file order to match JVM behavior.
    /// Using `IndexSet` to preserve insertion order, which is required for reflection APIs
    /// like `getDeclaredMethods()` to return methods in a consistent order.
    methods: MethodSet,
    /// Cached 1D array class (`[L<this>;` or `[<this>`) for lock-free `Array.newArray` fast path.
    /// Stored as `Weak` so unloadable/weak-hidden array classes are never pinned.
    cached_array_class_1d: OnceLock<Weak<Self>>,
    /// Raw [`ObjectHeader`] pointer of the `java.lang.Class` mirror for lock-free GC tracing.
    mirror_header: AtomicPtr<ObjectHeader>,
    object: RwLock<Option<ClassHeapValue>>,
    protection_domain: RwLock<Option<ClassHeapValue>>,
    signers: RwLock<Option<ClassHeapValue>>,
    /// Live-object constant pool patches installed by `Unsafe.defineAnonymousClass`.
    /// Boxed lazily to keep ordinary `Class` definitions compact.
    constant_pool_patches: OnceLock<Box<ConstantPoolPatches>>,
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
    module_name: RwLock<Option<Arc<str>>>,
    /// Fast-path flag indicating this class belongs to `"java.base"`, enabling lock-free
    /// same-module JPMS checks during bootstrap and steady-state resolution.
    is_java_base_module: AtomicBool,
    /// Cached `MagicAccessorImpl` ancestry (`0` = unknown, `1` = false, `2` = true).
    magic_accessor: AtomicU8,
    /// True if this class is `jdk/jfr/Event`, `jdk/internal/event/Event`, or any subclass thereof.
    jfr_event_hierarchy: AtomicBool,
    /// True if this class is a concrete (non-abstract, non-interface) JFR event subclass.
    jfr_event_class: AtomicBool,
    /// True if this JFR event subclass was excluded from instrumentation (e.g., overrode `commit`).
    jfr_excluded: AtomicBool,
    /// True once `JVM.retransformClasses` has installed JFR instrumentation bytecode.
    jfr_instrumented: AtomicBool,
    /// True once this class's estimated metadata bytes have been charged to VM metaspace.
    metaspace_charged: AtomicBool,
    /// True once eager signed-JAR verification has run for this class.
    signed_jar_verified: AtomicBool,
    /// True if any linked subclass overrides `java/lang/Object.finalize()V`.
    has_finalizable_subclass: AtomicBool,
    /// True once this class's `java.lang.Class` mirror has been registered in `ClassRegistry`.
    mirror_registered: AtomicBool,
    /// Raw [`ObjectHeader`] pointer of the canonical `java.lang.Module` bound to this class's
    /// mirror (non-moving Immix heap address), enabling lock-free cached `to_object` verification.
    canonical_module_header: AtomicPtr<ObjectHeader>,
    /// Lazily computed 64-bit fingerprint of this class's serialized `ClassFile` bytes, used by
    /// `LambdaProxyClassArchive` to validate archived non-bootstrap callers across RCDS runs.
    classfile_checksum: OnceLock<u64>,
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
        Self::from_definition(class_loader, class_file, false, false, false, None)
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
        strong_loader_link: bool,
        anonymous: bool,
        array_base_class: Option<Arc<Self>>,
    ) -> Result<Arc<Self>> {
        let base_weak_hidden = array_base_class
            .as_ref()
            .is_some_and(|base| base.weak_hidden);
        let weak_hidden = (hidden && !strong_loader_link) || base_weak_hidden;
        let base_unloadable = array_base_class
            .as_ref()
            .is_some_and(|base| base.unloadable);
        let loader_unloadable = class_loader
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|loader| loader.is_unloadable());
        let unloadable = weak_hidden || base_unloadable || loader_unloadable;

        let mut source_file = None;
        let mut is_sealed = false;

        if !class_file.attributes.is_empty() {
            for attribute in &class_file.attributes {
                match attribute {
                    Attribute::SourceFile {
                        source_file_index, ..
                    } if source_file.is_none() => {
                        let source_file_name =
                            class_file.constant_pool.try_get_utf8(*source_file_index)?;
                        source_file = Some(source_file_name.to_rust_string());
                    }
                    Attribute::PermittedSubclasses { .. } => {
                        is_sealed = true;
                    }
                    _ => {}
                }
            }
        }

        // Resolve and decode the name once, including for ordinary and array
        // definitions that do not need any synthetic members.
        let name = JavaString::from(class_file.class_name()?);
        let name_str = name.to_str_lossy().into_owned();
        let jdk_class = match name_str.as_bytes().first().copied() {
            Some(b'j') => {
                name_str.starts_with("java/")
                    || name_str.starts_with("javax/")
                    || name_str.starts_with("jdk/")
            }
            Some(b's') => name_str.starts_with("sun/"),
            Some(b'c') => name_str.starts_with("com/sun/"),
            Some(b'o') => {
                name_str.starts_with("org/w3c/")
                    || name_str.starts_with("org/xml/")
                    || name_str.starts_with("org/ietf/")
                    || name_str.starts_with("org/jcp/")
            }
            _ => false,
        };
        let vector_support = jdk_class && name_str == "jdk/internal/vm/vector/VectorSupport";
        let jfr_base_hierarchy = jdk_class && crate::jfr::is_jfr_event_base(&name_str);
        if jdk_class {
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
        }

        let mut static_fields = Vec::new();
        let mut static_values = Vec::new();
        let mut object_fields = Vec::new();
        let mut has_final_instance_fields = false;
        if !class_file.fields.is_empty() {
            let constant_pool = &class_file.constant_pool;
            for index in 0..class_file.fields.len() {
                let field_offset = u16::try_from(index)?;
                let field = Arc::new(Field::from_shared(&class_file, field_offset, index)?);
                if field.access_flags().contains(FieldAccessFlags::STATIC) {
                    static_fields.push(field.clone());
                    let value = field.default_static_value(constant_pool)?;
                    let kind = FlatFieldKind::from_field_type(field.field_type());
                    let storage = if unloadable {
                        StaticFieldStorage::new_unrooted(kind, value)
                    } else {
                        StaticFieldStorage::new(kind, value)
                    };
                    static_values.push(Arc::new(storage));
                } else {
                    if field.access_flags().contains(FieldAccessFlags::FINAL) {
                        has_final_instance_fields = true;
                    }
                    object_fields.push(field);
                }
            }
        }

        let mut methods = if class_file.methods.is_empty() {
            MethodSet::with_hasher(method_set_hasher())
        } else {
            MethodSet::with_capacity_and_hasher(class_file.methods.len(), method_set_hasher())
        };
        let mut has_final_instance_methods = false;
        let mut final_methods_bloom = 0u64;
        let mut declares_finalizer = false;
        let mut has_default_methods = false;
        let mut estimated_method_bytes = 0u64;
        if !class_file.methods.is_empty() {
            let is_scoped_memory_access_class =
                jdk_class && name_str == "jdk/internal/misc/ScopedMemoryAccess";
            let is_not_object = !jdk_class || name_str != "java/lang/Object";
            for index in 0..class_file.methods.len() {
                let method =
                    Method::from_shared(&class_file, index, is_scoped_memory_access_class)?;
                estimated_method_bytes =
                    estimated_method_bytes.saturating_add(method.code().len() as u64 + 64);
                if !method.is_static() {
                    if !method.is_abstract() {
                        has_default_methods = true;
                    }
                    if is_not_object
                        && !method.is_private()
                        && method.name() == "finalize"
                        && method.descriptor() == "()V"
                        && !method.is_empty_void_return()
                    {
                        declares_finalizer = true;
                    }
                    if !method.is_private()
                        && method.access_flags().contains(MethodAccessFlags::FINAL)
                    {
                        has_final_instance_methods = true;
                        final_methods_bloom |= Self::final_method_name_bloom(method.name());
                    }
                }
                methods.replace(MethodEntry(Arc::new(method)));
            }
        }

        if jdk_class {
            let initial_method_count = methods.len();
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
            let added_synthetic = methods.len().saturating_sub(initial_method_count) as u64;
            estimated_method_bytes =
                estimated_method_bytes.saturating_add(added_synthetic.saturating_mul(64));
        }

        Ok(Arc::new(Self {
            class_loader,
            name,
            name_str,
            hidden,
            strong_loader_link,
            weak_hidden,
            unloadable,
            anonymous,
            jdk_class,
            vector_support,
            array_base_class,
            source_file,
            class_file,
            redefined_payload: ristretto_gc::sync::RwLock::new(None),
            redefinition_version: AtomicU64::new(0),
            retransform_base_bytes: ristretto_gc::sync::RwLock::new(None),
            parent: RwLock::new(None),
            dynamic_nest_host: OnceLock::new(),
            field_layout: OnceLock::new(),
            subtype_display: OnceLock::new(),
            cached_collector: AtomicUsize::new(0),
            cached_type_id: AtomicU32::new(0),
            load_sequence: AtomicU32::new(0),
            extra_type_ids: OnceLock::new(),
            layout_frozen: AtomicBool::new(false),
            verification: OnceLock::new(),
            interfaces: RwLock::new(Vec::new()),
            static_fields,
            static_values,
            object_fields,
            has_final_instance_fields,
            has_final_instance_methods,
            declares_finalizer,
            has_default_methods,
            is_sealed,
            final_methods_bloom,
            inherited_final_methods_bloom: AtomicU64::new(final_methods_bloom),
            estimated_method_bytes,
            homogeneous_loader_hierarchy: AtomicBool::new(false),
            methods,
            cached_array_class_1d: OnceLock::new(),
            mirror_header: AtomicPtr::new(std::ptr::null_mut()),
            object: RwLock::new(None),
            protection_domain: RwLock::new(None),
            signers: RwLock::new(None),
            constant_pool_patches: OnceLock::new(),
            has_constant_pool_patches: AtomicBool::new(false),
            initialization_state: RwLock::new(InitializationState::NotInitialized),
            initialized: AtomicBool::new(false),
            initialization_notify: Notify::new(),
            module_name: RwLock::new(None),
            is_java_base_module: AtomicBool::new(false),
            magic_accessor: AtomicU8::new(0),
            jfr_event_hierarchy: AtomicBool::new(jfr_base_hierarchy),
            jfr_event_class: AtomicBool::new(false),
            jfr_excluded: AtomicBool::new(false),
            jfr_instrumented: AtomicBool::new(false),
            metaspace_charged: AtomicBool::new(false),
            signed_jar_verified: AtomicBool::new(false),
            has_finalizable_subclass: AtomicBool::new(false),
            mirror_registered: AtomicBool::new(false),
            canonical_module_header: AtomicPtr::new(std::ptr::null_mut()),
            classfile_checksum: OnceLock::new(),
        }))
    }

    /// Creates a hidden class from a `ClassFile` with a custom name suffix and explicit
    /// JEP 371 `STRONG_LOADER_LINK` linkage flag.
    ///
    /// The name will be formatted as `{original_name}+0x{suffix:016x}` internally, so
    /// `Class::getName` can report `{binary_name}/0x{suffix:016x}` as required for hidden
    /// classes by JEP 371.
    ///
    /// # Errors
    ///
    /// if the class file cannot be read.
    pub fn from_hidden_with_options(
        class_loader: Option<Weak<ClassLoader>>,
        mut class_file: ClassFile<'static>,
        suffix: u64,
        strong_loader_link: bool,
    ) -> Result<Arc<Self>> {
        let original_name = class_file.class_name()?.to_rust_string();
        let hidden_name = format!("{original_name}+0x{suffix:016x}");

        // Redirect the self-class entry while preserving the original UTF-8: string
        // literals and other metadata may share that entry with the class name.
        let hidden_name_index = class_file.constant_pool.add_utf8(&hidden_name)?;
        class_file
            .constant_pool
            .set(class_file.this_class, Constant::Class(hidden_name_index))?;

        Self::from_definition(
            class_loader,
            Arc::new(class_file),
            true,
            strong_loader_link,
            false,
            None,
        )
    }

    /// Creates a weak hidden class from a `ClassFile` with a custom name suffix.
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
        class_file: ClassFile<'static>,
        suffix: u64,
    ) -> Result<Arc<Self>> {
        Self::from_hidden_with_options(class_loader, class_file, suffix, false)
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

        Self::from_definition(class_loader, Arc::new(class_file), false, false, true, None)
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
        methods: &mut MethodSet,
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
            methods.replace(MethodEntry(Arc::new(method)));
        }
        Ok(())
    }

    /// Returns the 1-based load sequence assigned by this class's defining loader (`0` if unset).
    #[inline]
    #[must_use]
    pub fn load_sequence(&self) -> u32 {
        self.load_sequence.load(Ordering::Relaxed)
    }

    /// Records the 1-based load sequence assigned by the defining loader when first cached.
    #[inline]
    pub(crate) fn set_load_sequence(&self, seq: u32) {
        let _ = self
            .load_sequence
            .compare_exchange(0, seq, Ordering::Relaxed, Ordering::Relaxed);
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

    /// Returns `true` if this class's defining custom class loader has been unloaded.
    #[must_use]
    pub fn is_unloaded(&self) -> bool {
        self.class_loader
            .as_ref()
            .is_some_and(|weak| weak.upgrade().is_none_or(|loader| loader.is_unloaded()))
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
        if let Some(base) = &self.array_base_class {
            return base.module_name();
        }
        let module_name = self
            .module_name
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(module_name.as_deref().map(str::to_owned))
    }

    /// Borrow-friendly module name returning a shared `Arc<str>` without allocating a `String`.
    ///
    /// # Errors
    ///
    /// Returns an error if the lock is poisoned.
    pub fn module_name_arc(&self) -> Result<Option<Arc<str>>> {
        if let Some(base) = &self.array_base_class {
            return base.module_name_arc();
        }
        let module_name = self
            .module_name
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(module_name.clone())
    }

    /// Returns the cached 1D array class for this component class, if already created and live.
    #[inline]
    #[must_use]
    pub fn cached_array_class_1d(&self) -> Option<Arc<Self>> {
        self.cached_array_class_1d.get().and_then(Weak::upgrade)
    }

    /// Caches the 1D array class for this component class without extending its lifetime.
    #[inline]
    pub fn set_cached_array_class_1d(&self, array_class: &Arc<Self>) {
        let _ = self.cached_array_class_1d.set(Arc::downgrade(array_class));
    }

    /// Returns `true` if `self` and `other` belong to the same module (or both unnamed),
    /// using a lock-free fast path for `"java.base"` classes and avoiding `String` allocations.
    #[inline]
    #[must_use]
    pub fn same_module(&self, other: &Self) -> bool {
        let a = self.array_base_class.as_deref().unwrap_or(self);
        let b = other.array_base_class.as_deref().unwrap_or(other);
        if std::ptr::eq(a, b) {
            return true;
        }
        if a.is_java_base_module.load(Ordering::Acquire)
            && b.is_java_base_module.load(Ordering::Acquire)
        {
            return true;
        }
        let a_mod = a.module_name.read().ok().and_then(|g| g.clone());
        let b_mod = b.module_name.read().ok().and_then(|g| g.clone());
        match (a_mod, b_mod) {
            (None, None) => true,
            (Some(x), Some(y)) => Arc::ptr_eq(&x, &y) || *x == *y,
            _ => false,
        }
    }

    /// Returns `true` if any superclass of this class is `MagicAccessorImpl`.
    /// Cached in an `AtomicU8` once the class is linked so repeated access checks are O(1).
    #[inline]
    #[must_use]
    pub fn is_magic_accessor(&self) -> bool {
        match self.magic_accessor.load(Ordering::Acquire) {
            1 => return false,
            2 => return true,
            _ => {}
        }
        let mut current = self.parent().ok().flatten();
        let mut result = false;
        while let Some(parent) = current {
            if matches!(
                parent.name(),
                "sun/reflect/MagicAccessorImpl" | "jdk/internal/reflect/MagicAccessorImpl"
            ) {
                result = true;
                break;
            }
            match parent.magic_accessor.load(Ordering::Acquire) {
                1 => break,
                2 => {
                    result = true;
                    break;
                }
                _ => {}
            }
            current = parent.parent().ok().flatten();
        }
        if self.is_linked() {
            self.magic_accessor
                .store(if result { 2 } else { 1 }, Ordering::Release);
        }
        result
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
        static JAVA_BASE: OnceLock<Arc<str>> = OnceLock::new();
        let is_java_base = module.as_deref() == Some("java.base");
        let shared = module.map(|m| {
            if m == "java.base" {
                Arc::clone(JAVA_BASE.get_or_init(|| Arc::from("java.base")))
            } else {
                Arc::from(m)
            }
        });
        let mut module_name = self
            .module_name
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *module_name = shared;
        self.is_java_base_module
            .store(is_java_base, Ordering::Release);
        Ok(())
    }

    /// Borrowed variant of [`Self::set_module_name`] that avoids allocating a `String` for
    /// `"java.base"` classes during parallel CDS pre-construction.
    ///
    /// # Errors
    ///
    /// Returns an error if the lock is poisoned.
    pub fn set_module_name_str(&self, module: Option<&str>) -> Result<()> {
        static JAVA_BASE: OnceLock<Arc<str>> = OnceLock::new();
        let is_java_base = module == Some("java.base");
        let shared = module.map(|m| {
            if m == "java.base" {
                Arc::clone(JAVA_BASE.get_or_init(|| Arc::from("java.base")))
            } else {
                Arc::from(m)
            }
        });
        let mut module_name = self
            .module_name
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        *module_name = shared;
        self.is_java_base_module
            .store(is_java_base, Ordering::Release);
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

    /// Returns `true` if this class has already been charged against VM metaspace.
    #[must_use]
    pub fn is_metaspace_charged(&self) -> bool {
        self.metaspace_charged.load(Ordering::Acquire)
    }

    /// Atomically claims the one-time metaspace charge for this class.
    /// Returns `true` if this call won the `false -> true` transition.
    #[must_use]
    pub fn try_claim_metaspace_charge(&self) -> bool {
        !self.metaspace_charged.swap(true, Ordering::AcqRel)
    }

    /// Reverts a claimed metaspace charge if reservation failed (for example on `OutOfMemoryError`).
    pub fn clear_metaspace_charge(&self) {
        self.metaspace_charged.store(false, Ordering::Release);
    }

    /// Returns `true` if this class (excluding `java/lang/Object`) declares a non-empty instance
    /// `finalize()V` override.
    #[inline]
    #[must_use]
    pub const fn declares_finalizer(&self) -> bool {
        self.declares_finalizer
    }

    /// Returns `true` if this class/interface declares at least one non-abstract, non-static method.
    #[inline]
    #[must_use]
    pub const fn has_default_methods(&self) -> bool {
        self.has_default_methods
    }

    /// Returns `true` if this class file carries a `PermittedSubclasses` attribute (sealed type).
    #[inline]
    #[must_use]
    pub const fn is_sealed(&self) -> bool {
        self.is_sealed
    }

    /// Computes a 2-bit 64-bit Bloom mask for a method name.
    #[inline]
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "only low 6 bits of FNV-1a hash are used for Bloom bit positions"
    )]
    pub(crate) fn final_method_name_bloom(name: &str) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in name.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let b1 = (h as u32) & 63;
        let b2 = ((h >> 16) as u32) & 63;
        (1u64 << b1) | (1u64 << b2)
    }

    /// Returns the 64-bit Bloom filter of non-static, non-private `final` method names declared
    /// directly by this class.
    #[inline]
    #[must_use]
    pub(crate) const fn final_methods_bloom(&self) -> u64 {
        self.final_methods_bloom
    }

    /// Returns the cumulative 64-bit Bloom filter of `final` instance method names across this
    /// class and all of its superclasses (valid once linked).
    #[inline]
    #[must_use]
    pub(crate) fn inherited_final_methods_bloom(&self) -> u64 {
        self.inherited_final_methods_bloom.load(Ordering::Acquire)
    }

    /// Returns `true` if this class has at least one direct linked interface without cloning.
    #[inline]
    #[must_use]
    pub fn has_interfaces_fast(&self) -> bool {
        self.interfaces
            .read()
            .is_ok_and(|ifaces| !ifaces.is_empty())
    }

    /// Returns `true` once verified that this class and every transitive supertype share the same
    /// defining class loader.
    #[inline]
    #[must_use]
    pub(crate) fn is_homogeneous_loader_hierarchy(&self) -> bool {
        self.homogeneous_loader_hierarchy.load(Ordering::Acquire)
    }

    /// Marks this class's entire supertype hierarchy as sharing a single defining class loader.
    #[inline]
    pub(crate) fn mark_homogeneous_loader_hierarchy(&self) {
        self.homogeneous_loader_hierarchy
            .store(true, Ordering::Release);
    }

    /// Returns the precomputed method metadata byte estimate used for VM metaspace accounting.
    #[inline]
    #[must_use]
    pub const fn estimated_method_bytes(&self) -> u64 {
        self.estimated_method_bytes
    }

    /// Returns `true` if any linked subclass of this class overrides `java/lang/Object.finalize()V`.
    #[inline]
    #[must_use]
    pub fn has_finalizable_subclass(&self) -> bool {
        self.has_finalizable_subclass.load(Ordering::SeqCst)
    }

    /// Records that a linked subclass of this class overrides `java/lang/Object.finalize()V`.
    #[inline]
    pub fn mark_finalizable_subclass(&self) {
        self.has_finalizable_subclass.store(true, Ordering::SeqCst);
    }

    /// Returns `true` if this class's `java.lang.Class` mirror has been registered in
    /// `ClassRegistry`.
    #[inline]
    #[must_use]
    pub fn is_mirror_registered(&self) -> bool {
        self.mirror_registered.load(Ordering::Acquire)
    }

    /// Marks this class's `java.lang.Class` mirror as registered in `ClassRegistry`.
    #[inline]
    pub fn mark_mirror_registered(&self) {
        self.mirror_registered.store(true, Ordering::Release);
    }

    /// Returns the raw [`ObjectHeader`] pointer of the canonical `java.lang.Module` last verified
    /// on this class's mirror (or null if not yet bound to a canonical module).
    #[inline]
    #[must_use]
    pub fn canonical_module_header(&self) -> *mut ObjectHeader {
        self.canonical_module_header.load(Ordering::Acquire)
    }

    /// Records the raw [`ObjectHeader`] pointer of the canonical `java.lang.Module` bound to this
    /// class's mirror.
    #[inline]
    pub fn set_canonical_module_header(&self, header: *mut ObjectHeader) {
        self.canonical_module_header
            .store(header, Ordering::Release);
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

    /// Returns `true` if this hidden class was defined with JEP 371 `ClassOption.STRONG`.
    #[inline]
    #[must_use]
    pub const fn is_strong_loader_link(&self) -> bool {
        self.strong_loader_link
    }

    /// Returns `true` if this is a weak hidden class (or an array thereof) that may unload while
    /// its defining class loader remains live.
    #[inline]
    #[must_use]
    pub const fn is_weak_hidden(&self) -> bool {
        self.weak_hidden
    }

    /// Returns `true` if this class is eligible for JLS §12.7 / JEP 371 class unloading.
    #[inline]
    #[must_use]
    pub const fn is_unloadable(&self) -> bool {
        self.unloadable
    }

    /// Returns `true` if this class lives in a standard JDK/platform package (`java/`, `jdk/`,
    /// `sun/`, etc.).
    #[inline]
    #[must_use]
    pub const fn is_jdk_class(&self) -> bool {
        self.jdk_class
    }

    /// Returns `true` if this class is `jdk/internal/vm/vector/VectorSupport`.
    #[inline]
    #[must_use]
    pub const fn is_vector_support(&self) -> bool {
        self.vector_support
    }

    /// Returns the raw [`ObjectHeader`] pointer of this class's `java.lang.Class` mirror, or null
    /// if no mirror has been attached or the class has been cleared for unloading.
    #[inline]
    #[must_use]
    pub fn mirror_header_raw(&self) -> *mut ObjectHeader {
        self.mirror_header.load(Ordering::Acquire)
    }

    /// Returns the weak handle to this unloadable class's `java.lang.Class` mirror, if attached.
    #[must_use]
    pub fn mirror_weak(&self) -> Option<GcObjectWeak> {
        let guard = self
            .object
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref() {
            Some(ClassHeapValue::Unrooted { weak, .. }) => Some(weak.clone()),
            _ => None,
        }
    }

    /// Estimates this class's metaspace footprint in bytes (matching VM metaspace accounting).
    #[must_use]
    pub fn estimated_metaspace_bytes(&self) -> u64 {
        256u64
            .saturating_add((self.class_file.constant_pool.len() as u64).saturating_mul(24))
            .saturating_add((self.class_file.fields.len() as u64).saturating_mul(48))
            .saturating_add(self.estimated_method_bytes)
    }

    /// Returns a lazily computed, deterministic 64-bit checksum of this class's `ClassFile` bytes.
    #[must_use]
    pub fn classfile_checksum(&self) -> u64 {
        *self.classfile_checksum.get_or_init(|| {
            let cf = self.current_class_file();
            let mut bytes = Vec::with_capacity(4096);
            if cf.to_bytes(&mut bytes).is_err() {
                return 0;
            }
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in &bytes {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        })
    }

    /// Visits all off-heap managed references owned by this unloadable class during GC marking.
    ///
    /// Called synchronously by the GC class-unloading hook (for Young GC root scanning and during
    /// Full GC fixpoint marking once this class's mirror is reachable). Never calls weak upgrades
    /// or acquires GC reference-processing locks.
    pub fn visit_unloadable_heap_refs(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        for storage in &self.static_values {
            let hdr = storage.raw_header_for_gc();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        if let Some(pd) = self
            .protection_domain
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let hdr = pd.raw_header();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        if let Some(signers) = self
            .signers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let hdr = signers.raw_header();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        if self.has_constant_pool_patches.load(Ordering::Acquire)
            && let Some(lock) = self.constant_pool_patches.get()
            && let Some(patches) = lock
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            for value in patches.values() {
                let hdr = value.raw_header();
                if !hdr.is_null() {
                    visit(hdr);
                }
            }
        }
        if let Some(base) = &self.array_base_class {
            let hdr = base.mirror_header_raw();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        if let Some(parent) = self
            .parent
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && parent.is_unloadable()
        {
            let hdr = parent.mirror_header_raw();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        for iface in self
            .interfaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            if iface.is_unloadable() {
                let hdr = iface.mirror_header_raw();
                if !hdr.is_null() {
                    visit(hdr);
                }
            }
        }
        if let Some(host) = self.dynamic_nest_host.get()
            && host.is_unloadable()
        {
            let hdr = host.mirror_header_raw();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
        if let Some(loader) = self.class_loader.as_ref().and_then(Weak::upgrade)
            && loader.is_unloadable()
        {
            let hdr = loader.object_header_raw();
            if !hdr.is_null() {
                visit(hdr);
            }
        }
    }

    /// Get the class file.
    #[must_use]
    pub fn class_file(&self) -> &ClassFile<'static> {
        &self.class_file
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
    /// Returns an error if the parent lock is poisoned, or if attempting to change the superclass
    /// of a class whose layout has already been finalized or whose GC type descriptor has already
    /// been registered.
    pub fn set_parent(&self, parent: Option<Arc<Self>>) -> Result<()> {
        let mut parent_guard = self
            .parent
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        let is_linked = self.is_linked();
        let has_gc_type_id = self.cached_collector.load(Ordering::Acquire) != 0
            || self.extra_type_ids.get().is_some()
            || self.layout_frozen.load(Ordering::Acquire);
        if is_linked || has_gc_type_id {
            let same = match (&*parent_guard, &parent) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            };
            if !same {
                let reason = if is_linked {
                    "Cannot change superclass of linked "
                } else {
                    "Cannot change superclass after GC type registration for "
                };
                return Err(InternalError([reason, self.name()].concat()));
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
    pub fn verify_cached(&self) -> &std::result::Result<(), VerificationFailure> {
        self.verification.get_or_init(|| {
            self.class_file.verify().map_err(|error| {
                let error_class = match &error {
                    ristretto_classfile::Error::VerificationError(verify_error) => {
                        ErrorClass::classify(verify_error)
                    }
                    ristretto_classfile::Error::InvalidVersion { .. } => {
                        ErrorClass::UnsupportedClassVersionError
                    }
                    _ => ErrorClass::ClassFormatError,
                };
                VerificationFailure::new(error_class, error.to_string())
            })
        })
    }

    /// Verify this definition once using the provided verification closure,
    /// retaining both success and failure.
    pub fn verify_cached_with<F>(&self, verify: F) -> &std::result::Result<(), VerificationFailure>
    where
        F: FnOnce() -> std::result::Result<(), VerificationFailure>,
    {
        self.verification.get_or_init(verify)
    }

    /// Whether bytecode verification has already been executed for this class.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.verification.get().is_some()
    }

    /// Whether bytecode verification has completed successfully (`Ok(())`) for this class.
    #[must_use]
    pub fn is_verified_ok(&self) -> bool {
        matches!(self.verification.get(), Some(Ok(())))
    }

    /// Whether the superclass, interfaces and field layout have been finalized.
    #[must_use]
    pub fn is_linked(&self) -> bool {
        self.field_layout.get().is_some()
    }
}

impl Display for Class {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl Eq for Class {}

impl Hash for Class {
    fn hash<H: Hasher>(&self, state: &mut H) {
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
        let (Ok(self_object), Ok(other_object)) = (self.object(), other.object()) else {
            return false;
        };

        self.name() == other.name()
            && self.source_file == other.source_file
            && self.class_file == other.class_file
            && *self_parent == *other_parent
            && *self_interfaces == *other_interfaces
            && self.static_fields == other.static_fields
            && self.object_fields == other.object_fields
            && self.methods.len() == other.methods.len()
            && self.methods.iter().all(|entry| {
                other
                    .methods
                    .get(entry)
                    .is_some_and(|other_entry| entry.0 == other_entry.0)
            })
            && self_object == other_object
    }
}

impl ristretto_gc::HeapOwner for Class {
    fn release_heap_roots(&self) {
        for value in &self.static_values {
            value.clear_for_unload();
        }
        self.mirror_header
            .store(std::ptr::null_mut(), Ordering::Release);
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
        if let Some(lock) = self.constant_pool_patches.get() {
            *lock
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }
}

#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod unloading_tests {
    use super::*;
    use crate::{ClassLoader, ClassPath, GcObject, Value};
    use ristretto_classfile::{BaseType, ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_gc::GarbageCollector;

    fn make_cf(name: &str, is_interface: bool) -> Result<ClassFile<'static>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let mut flags = ClassAccessFlags::PUBLIC;
        if is_interface {
            flags |= ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT;
        }
        Ok(ClassFile {
            constant_pool: pool,
            access_flags: flags,
            this_class,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn test_unloadable_class_visit_heap_refs_and_mirror_weak() -> Result<()> {
        let gc = GarbageCollector::new();
        let custom_loader = ClassLoader::new_custom("unloadable", ClassPath::new(Vec::new()));
        let loader_weak = Arc::downgrade(&custom_loader);

        let parent = Class::from(Some(loader_weak.clone()), make_cf("UnloadParent", false)?)?;
        let iface = Class::from(Some(loader_weak.clone()), make_cf("UnloadIface", true)?)?;
        let host = Class::from(Some(loader_weak.clone()), make_cf("UnloadHost", false)?)?;
        let child = Class::from(Some(loader_weak), make_cf("UnloadChild", false)?)?;

        let parent_mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let iface_mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let host_mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let child_mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let pd = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let signers = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        let patch_val = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));

        parent.set_object(Some(parent_mirror))?;
        iface.set_object(Some(iface_mirror))?;
        host.set_object(Some(host_mirror))?;
        child.set_object(Some(child_mirror))?;
        child.set_parent(Some(parent))?;
        child.set_interfaces(vec![iface])?;
        child.set_dynamic_nest_host(host)?;
        child.set_protection_domain(Some(pd))?;
        child.set_signers(Some(signers))?;
        let mut patches = AHashMap::default();
        patches.insert(1, patch_val);
        child.set_constant_pool_patches(patches)?;

        assert!(!child.is_strong_loader_link());
        assert!(child.mirror_weak().is_some());

        let mut visited = Vec::new();
        child.visit_unloadable_heap_refs(&mut |hdr| visited.push(hdr));
        // Must visit protection_domain, signers, cp patch, parent mirror, interface mirror, nest host mirror.
        assert!(visited.len() >= 6);

        // Also cover array_base_class, custom loader object_header_raw, static ref, and release_heap_roots.
        let loader_obj = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 2)?;
        custom_loader
            .set_object(Some(Value::Object(Some(loader_obj))))
            .await;
        let arr_of_child = custom_loader.array_class(&child, 1).await?;
        let mut arr_visited = Vec::new();
        arr_of_child.visit_unloadable_heap_refs(&mut |hdr| arr_visited.push(hdr));
        assert_ne!(arr_visited.len(), 0);

        let mut static_cf = make_cf("StaticUnload", false)?;
        let sf_n = static_cf.constant_pool.add_utf8("s")?;
        let sf_d = static_cf.constant_pool.add_utf8("Ljava/lang/Object;")?;
        static_cf.fields.push(ristretto_classfile::Field {
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            name_index: sf_n,
            descriptor_index: sf_d,
            field_type: FieldType::Object(JavaString::from("java/lang/Object")),
            attributes: Vec::new(),
        });
        let static_cls = Class::from(Some(Arc::downgrade(&custom_loader)), static_cf)?;
        let s_val = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            2,
        )?));
        static_cls.set_static_value("s", s_val)?;
        let mut s_visited = Vec::new();
        static_cls.visit_unloadable_heap_refs(&mut |hdr| s_visited.push(hdr));
        assert!(s_visited.len() >= 2);

        ristretto_gc::HeapOwner::release_heap_roots(&*child);
        ristretto_gc::HeapOwner::release_heap_roots(&*static_cls);
        Ok(())
    }

    #[test]
    fn test_class_misc_display_hash_magic_accessor_nest_host_and_dropped_loader() -> Result<()> {
        use std::collections::hash_map::DefaultHasher;

        let vf = VerificationFailure::new(ErrorClass::VerifyError, "bad bytecode");
        assert_eq!(format!("{vf}"), "bad bytecode");

        // Dropped class loader returns InternalError on class_loader().
        let loader = ClassLoader::new("ephemeral", ClassPath::new(Vec::new()));
        let orphan = Class::from(Some(Arc::downgrade(&loader)), make_cf("OrphanCls", false)?)?;
        drop(loader);
        assert!(orphan.class_loader().is_err());

        // Hash, PartialEq (same ptr + different), array_component_type on non-array.
        let mut h = DefaultHasher::new();
        orphan.hash(&mut h);
        assert_eq!(*orphan, *orphan);
        assert_eq!(orphan.array_component_type(), "");

        // Duplicate set_nest_host fails.
        let host = Class::from(None, make_cf("NestHostCls", false)?)?;
        orphan.set_dynamic_nest_host(host.clone())?;
        assert!(orphan.set_dynamic_nest_host(host).is_err());

        // MagicAccessorImpl caching across linked parent/child hierarchy.
        let magic = Class::from(None, make_cf("sun/reflect/MagicAccessorImpl", false)?)?;
        magic.finalize_field_layout()?;
        let sub1 = Class::from(None, make_cf("MagicSub1", false)?)?;
        sub1.set_parent(Some(magic))?;
        sub1.finalize_field_layout()?;
        let sub2 = Class::from(None, make_cf("MagicSub2", false)?)?;
        sub2.set_parent(Some(sub1.clone()))?;
        sub2.finalize_field_layout()?;
        assert!(sub1.is_magic_accessor());
        assert!(sub2.is_magic_accessor());
        assert!(sub2.is_magic_accessor());

        // Non-magic linked class caches `1` (false).
        let plain = Class::from(None, make_cf("PlainCls", false)?)?;
        plain.finalize_field_layout()?;
        assert!(!plain.is_magic_accessor());
        assert!(!plain.is_magic_accessor());
        Ok(())
    }
}
