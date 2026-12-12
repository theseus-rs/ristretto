use crate::Error::{InternalError, PoisonedLock};
use crate::{ClassLoader, ClassValueSlot, Field, Method, Result};
use ahash::AHashMap;
use indexmap::IndexMap;
use portable_atomic::AtomicU64;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::verifiers::bytecode::ErrorClass;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Constant, ConstantPool, FieldAccessFlags, FieldType, JavaStr,
    JavaString, MethodAccessFlags,
};
use std::fmt::Display;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use tokio::sync::Notify;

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
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
pub struct Class {
    class_loader: Option<Weak<ClassLoader>>,
    /// True when defined by an unloadable custom class loader (JLS §12.7).
    unloadable: bool,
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
    /// Methods declared in this class, stored in class file order to match JVM behavior.
    /// Using `IndexMap` to preserve insertion order, which is required for reflection APIs
    /// like `getDeclaredMethods()` to return methods in a consistent order.
    methods: IndexMap<String, Arc<Method>>,
    object: RwLock<Option<ClassValueSlot>>,
    protection_domain: RwLock<Option<ClassValueSlot>>,
    signers: RwLock<Option<ClassValueSlot>>,
    /// Live-object constant pool patches installed by `Unsafe.defineAnonymousClass`.
    constant_pool_patches: RwLock<Option<AHashMap<u16, ClassValueSlot>>>,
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
    /// True once this class's estimated metadata bytes have been charged to VM metaspace.
    metaspace_charged: AtomicBool,
    /// True once eager signed-JAR verification has run for this class.
    signed_jar_verified: AtomicBool,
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

        let unloadable = class_loader
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|loader| loader.is_unloadable());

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
                static_values.push(Arc::new(StaticFieldStorage::new_with_weak(
                    kind, value, unloadable,
                )));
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
            unloadable,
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
            metaspace_charged: AtomicBool::new(false),
            signed_jar_verified: AtomicBool::new(false),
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

    /// Returns true if this class is defined by an unloadable custom class loader (JLS §12.7).
    #[must_use]
    pub const fn is_unloadable(&self) -> bool {
        self.unloadable
    }

    /// Returns true if this class's defining custom class loader has been unloaded by GC.
    #[must_use]
    pub fn is_unloaded(&self) -> bool {
        if !self.unloadable {
            return false;
        }
        self.class_loader
            .as_ref()
            .is_none_or(|weak| weak.upgrade().is_none_or(|loader| loader.is_unloaded()))
    }

    /// Lock-free lookup of this class's defining custom `ClassLoader`'s raw `ObjectHeader`
    /// pointer (for stack-frame root scanning and GC keep-alive tracking).
    ///
    /// Returns `None` for non-unloadable built-in classes or unloaded loaders.
    #[must_use]
    pub fn defining_loader_header_raw(&self) -> Option<*mut ristretto_gc::ObjectHeader> {
        if !self.unloadable {
            return None;
        }
        let loader = self.class_loader.as_ref()?.upgrade()?;
        let ptr = loader.object_header_raw();
        (!ptr.is_null()).then_some(ptr)
    }

    /// Visits all non-null weak heap headers owned by this class (mirror, metadata, static
    /// reference fields, and defining loaders of supertypes/base elements) for GC reachability
    /// hooks.
    pub fn visit_weak_headers(&self, visitor: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader)) {
        let mut emit = |hdr: *mut ristretto_gc::ObjectHeader| {
            if !hdr.is_null() {
                visitor(hdr);
            }
        };
        if let Ok(guard) = self.object.read()
            && let Some(slot) = guard.as_ref()
        {
            emit(slot.weak_header_raw());
        }
        if let Ok(guard) = self.protection_domain.read()
            && let Some(slot) = guard.as_ref()
        {
            emit(slot.weak_header_raw());
        }
        if let Ok(guard) = self.signers.read()
            && let Some(slot) = guard.as_ref()
        {
            emit(slot.weak_header_raw());
        }
        if self.has_constant_pool_patches.load(Ordering::Acquire)
            && let Ok(guard) = self.constant_pool_patches.read()
            && let Some(patches) = guard.as_ref()
        {
            for slot in patches.values() {
                emit(slot.weak_header_raw());
            }
        }
        for storage in &self.static_values {
            emit(storage.weak_header_raw());
        }
        if let Ok(guard) = self.parent.read()
            && let Some(parent) = guard.as_ref()
            && let Some(hdr) = parent.defining_loader_header_raw()
        {
            emit(hdr);
        }
        if let Ok(guard) = self.interfaces.read() {
            for iface in guard.iter() {
                if let Some(hdr) = iface.defining_loader_header_raw() {
                    emit(hdr);
                }
            }
        }
        if let Some(base) = self.array_base_class.as_ref()
            && let Some(hdr) = base.defining_loader_header_raw()
        {
            emit(hdr);
        }
        if let Some(host) = self.dynamic_nest_host.get()
            && let Some(hdr) = host.defining_loader_header_raw()
        {
            emit(hdr);
        }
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
            && self.methods == other.methods
            && self_object == other_object
    }
}

impl ristretto_gc::HeapOwner for Class {
    fn release_heap_roots(&self) {
        for value in &self.static_values {
            value.clear_reference();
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
mod tests;
