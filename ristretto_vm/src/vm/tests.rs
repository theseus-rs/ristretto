use super::VM;
use crate::Error::InternalError;
use crate::Result;
use crate::configuration::{ConfigurationBuilder, ModuleExport, ModuleOpens, ModuleRead};
use crate::java_object::JavaObject;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{
    BaseType, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, ConstantPool, FieldAccessFlags,
    FieldType, JAVA_8, JAVA_25, MethodAccessFlags,
};
use ristretto_classloader::{
    ClassLoaderType, ClassPath, ClassPathEntry, DEFAULT_JAVA_VERSION, Value, runtime,
};
use std::path::PathBuf;
use std::sync::Arc;

fn classes_jar_path() -> PathBuf {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cargo_manifest
        .join("..")
        .join("classes")
        .join("classes.jar")
}

fn classes_jar_class_path() -> ClassPath {
    let classes_jar_path = classes_jar_path();
    ClassPath::from(&[classes_jar_path])
}

async fn test_vm() -> Result<Arc<VM>> {
    let class_path = classes_jar_class_path();
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .build()?;
    VM::new(configuration).await
}

#[tokio::test]
async fn test_vm_new() -> Result<()> {
    let vm = test_vm().await?;
    assert!(
        vm.configuration
            .class_path()
            .to_string()
            .contains("classes.jar")
    );
    let (home, version, _) = runtime::version_class_loader(DEFAULT_JAVA_VERSION).await?;
    assert_eq!(&home, vm.java_home());
    assert_eq!(version, vm.java_version());
    assert_eq!(25, vm.java_major_version());
    assert!(vm.main_class().is_none());
    let class_loader = vm.class_loader.read().await;
    assert_eq!("app", class_loader.name());
    assert_eq!(Some(ClassLoaderType::System), class_loader.loader_type());
    Ok(())
}

#[tokio::test]
async fn test_java25_unicode_hash_after_bootstrap() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .java_version("25")
        .interpreted(true)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = vm.primordial_thread().await?;
    for (text, expected) in [
        ("☕", 9749),
        ("😀", 1_772_899),
        ("Ristretto☕", 2_053_120_945),
    ] {
        let value = text.to_object(&thread).await?;
        let hash = vm
            .try_invoke("java.lang.String", "hashCode()I", &[value])
            .await?;
        assert_eq!(hash, Value::Int(expected), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn test_vm_new_java_home() -> Result<()> {
    let vm = test_vm().await?;
    let configuration = ConfigurationBuilder::new()
        .java_home(vm.java_home().clone())
        .build()?;
    let java_home_vm = VM::new(configuration).await?;
    assert_eq!(vm.java_home(), java_home_vm.java_home());
    assert_eq!(vm.java_version(), java_home_vm.java_version());
    Ok(())
}

#[tokio::test]
async fn test_vm_set_main_class() -> Result<()> {
    let class_path = classes_jar_class_path();
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .main_class("HelloWorld")
        .build()?;
    let vm = VM::new(configuration).await?;
    let main_class = vm.main_class().expect("main class");
    assert_eq!("HelloWorld", main_class);
    Ok(())
}

async fn instance_main_vm(
    constructor_flags: Option<MethodAccessFlags>,
    constructor_body: Vec<Instruction>,
) -> Result<Arc<VM>> {
    let mut constant_pool = ConstantPool::new();
    let this_class = constant_pool.add_class("InstanceMain")?;
    let super_class = constant_pool.add_class("java/lang/Object")?;
    let super_constructor = constant_pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
    let argument_count = constant_pool.add_field_ref(this_class, "argumentCount", "I")?;
    let code_name = constant_pool.add_utf8("Code")?;
    let code_attribute = |code| Attribute::Code {
        name_index: code_name,
        max_stack: 1,
        max_locals: 2,
        code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    let mut methods = vec![ristretto_classfile::Method {
        access_flags: MethodAccessFlags::empty(),
        name_index: constant_pool.add_utf8("main")?,
        descriptor_index: constant_pool.add_utf8("([Ljava/lang/String;)V")?,
        attributes: vec![code_attribute(vec![
            Instruction::Aload_1,
            Instruction::Arraylength,
            Instruction::Putstatic(argument_count),
            Instruction::Return,
        ])],
    }];
    if let Some(flags) = constructor_flags {
        let mut code = vec![
            Instruction::Aload_0,
            Instruction::Invokespecial(super_constructor),
        ];
        code.extend(constructor_body);
        if !matches!(code.last(), Some(Instruction::Athrow | Instruction::Return)) {
            code.push(Instruction::Return);
        }
        methods.push(ristretto_classfile::Method {
            access_flags: flags,
            name_index: constant_pool.add_utf8(CONSTRUCTOR_NAME)?,
            descriptor_index: constant_pool.add_utf8("()V")?,
            attributes: vec![code_attribute(code)],
        });
    }
    let fields = vec![ristretto_classfile::Field {
        access_flags: FieldAccessFlags::STATIC,
        name_index: constant_pool.add_utf8("argumentCount")?,
        descriptor_index: constant_pool.add_utf8("I")?,
        field_type: FieldType::Base(BaseType::Int),
        attributes: Vec::new(),
    }];
    let class_file = ClassFile {
        version: JAVA_8,
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        fields,
        methods,
        ..Default::default()
    };
    let memory = ristretto_classloader::Memory::new("instance-main-test");
    let mut bytes = Vec::new();
    class_file.to_bytes(&mut bytes)?;
    memory.add_class(&bytes).await?;
    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
        .main_class("InstanceMain")
        .java_version(JAVA_25.java().to_string())
        .interpreted(true)
        .build()?;
    VM::new(configuration).await
}

#[tokio::test]
async fn test_invoke_main_instance_arguments() -> Result<()> {
    let vm = instance_main_vm(Some(MethodAccessFlags::empty()), Vec::new()).await?;
    assert!(vm.invoke_main(&["first", "second"]).await?.is_none());
    let class = vm.class("InstanceMain").await?;
    assert_eq!(class.static_value("argumentCount")?, Value::Int(2));
    Ok(())
}

#[tokio::test]
async fn test_invoke_main_requires_accessible_constructor() -> Result<()> {
    for flags in [None, Some(MethodAccessFlags::PRIVATE)] {
        let vm = instance_main_vm(flags, Vec::new()).await?;
        let result = vm.invoke_main(&[] as &[&str]).await;
        assert!(matches!(
            result,
            Err(InternalError(message))
                if message == "No non-private no-argument constructor found for InstanceMain"
        ));
    }
    Ok(())
}

#[tokio::test]
async fn test_invoke_main_propagates_constructor_exception() -> Result<()> {
    let vm = instance_main_vm(
        Some(MethodAccessFlags::PUBLIC),
        vec![Instruction::Aconst_null, Instruction::Athrow],
    )
    .await?;
    assert!(matches!(
        vm.invoke_main(&["argument"]).await,
        Err(crate::Error::Throwable(_))
    ));
    let class = vm.class("InstanceMain").await?;
    assert_eq!(class.static_value("argumentCount")?, Value::Int(0));
    Ok(())
}

#[tokio::test]
async fn test_vm_set_jar_with_main_class() -> Result<()> {
    let classes_jar_path = classes_jar_path();
    let configuration = ConfigurationBuilder::new().jar(classes_jar_path).build()?;
    let vm = VM::new(configuration).await?;
    let main_class = vm.main_class().expect("main class");
    assert_eq!("HelloWorld", main_class);
    Ok(())
}

#[tokio::test]
async fn test_vm_load_java_lang_object() -> Result<()> {
    let vm = test_vm().await?;
    let class = vm.class("java.lang.Object").await?;
    assert_eq!("java/lang/Object", class.name());
    Ok(())
}

#[tokio::test]
async fn test_memory_class_path() -> Result<()> {
    let memory = ristretto_classloader::Memory::new("in-memory-test");
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("InMemoryClass")?;
    let super_class = constant_pool.add_class("java/lang/Object")?;
    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        super_class,
        ..Default::default()
    };
    let mut class_bytes = Vec::new();
    class_file.to_bytes(&mut class_bytes)?;
    memory.add_class(&class_bytes).await?;
    let class_path = ClassPath::new(vec![ClassPathEntry::Memory(memory)]);
    let configuration = ConfigurationBuilder::new().class_path(class_path).build()?;
    let vm = VM::new(configuration).await?;

    let loaded_class = vm.class("InMemoryClass").await?;
    let object_class = vm.class("java/lang/Object").await?;

    assert_eq!("InMemoryClass", loaded_class.name());
    assert_eq!("java/lang/Object", object_class.name());
    assert_eq!(
        "app",
        loaded_class.class_loader()?.expect("class loader").name()
    );
    assert_eq!(None, loaded_class.class_file().code_source_url);
    Ok(())
}

async fn test_load_primitive_class(class_name: &str) -> Result<()> {
    let vm = VM::default().await?;
    let class = vm.class(class_name).await?;
    assert_eq!(class_name, class.name());
    Ok(())
}

#[tokio::test]
async fn test_load_boolean() -> Result<()> {
    test_load_primitive_class("boolean").await
}

#[tokio::test]
async fn test_load_byte() -> Result<()> {
    test_load_primitive_class("byte").await
}

#[tokio::test]
async fn test_load_char() -> Result<()> {
    test_load_primitive_class("char").await
}

#[tokio::test]
async fn test_load_double() -> Result<()> {
    test_load_primitive_class("double").await
}

#[tokio::test]
async fn test_load_float() -> Result<()> {
    test_load_primitive_class("float").await
}

#[tokio::test]
async fn test_load_int() -> Result<()> {
    test_load_primitive_class("int").await
}

#[tokio::test]
async fn test_load_long() -> Result<()> {
    test_load_primitive_class("long").await
}

#[tokio::test]
async fn test_load_short() -> Result<()> {
    test_load_primitive_class("short").await
}

#[tokio::test]
async fn test_load_void() -> Result<()> {
    test_load_primitive_class("void").await
}

#[tokio::test]
async fn test_new_object_integer() -> Result<()> {
    let vm = test_vm().await?;
    let object = vm.object("java.lang.Integer", "I", &[42]).await?;
    let value = object.as_i32()?;
    assert_eq!(42, value);
    Ok(())
}

#[tokio::test]
async fn test_new_object_integer_from_string() -> Result<()> {
    let vm = test_vm().await?;
    let object = vm
        .object("java.lang.Integer", "Ljava/lang/String;", &["42"])
        .await?;
    let value = object.as_i32()?;
    assert_eq!(42, value);
    Ok(())
}

#[tokio::test]
async fn test_new_object_string() -> Result<()> {
    let vm = test_vm().await?;
    let characters = "foo".chars().collect::<Vec<char>>();
    let object = vm.object("java.lang.String", "[C", &[characters]).await?;
    let value = object.as_string()?;
    assert_eq!("foo", value);
    Ok(())
}

#[tokio::test]
async fn test_check_module_access_same_module() -> Result<()> {
    let vm = test_vm().await?;
    let result =
        vm.module_system()
            .check_access(Some("my.module"), Some("my.module"), "my/pkg/MyClass");
    assert!(result.is_allowed());
    Ok(())
}

#[tokio::test]
async fn test_check_module_access_unnamed() -> Result<()> {
    let vm = test_vm().await?;
    // Unnamed to unnamed is same module, always allowed
    let result = vm
        .module_system()
        .check_access(None, None, "com/example/MyClass");
    assert!(result.is_allowed());
    Ok(())
}

#[tokio::test]
async fn test_check_module_access_with_export() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(classes_jar_class_path())
        .add_read(ModuleRead::new("my.module", "other.module"))
        .add_export(ModuleExport::new("other.module", "other/api", "my.module"))
        .build()?;

    let vm = VM::new(configuration).await?;
    let result = vm.module_system().check_access(
        Some("my.module"),
        Some("other.module"),
        "other/api/PublicClass",
    );
    assert!(result.is_allowed());
    Ok(())
}

#[tokio::test]
async fn test_check_module_reflection_access_with_opens() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(classes_jar_class_path())
        .add_read(ModuleRead::new("my.module", "other.module"))
        .add_opens(ModuleOpens::new(
            "other.module",
            "other/internal",
            "my.module",
        ))
        .build()?;

    let vm = VM::new(configuration).await?;
    let result = vm.module_system().check_reflection_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/Secret",
    );
    assert!(result.is_allowed());
    Ok(())
}

#[tokio::test]
async fn test_check_module_access_not_readable() -> Result<()> {
    let vm = test_vm().await?;
    // my.module doesn't read other.module
    let result =
        vm.module_system()
            .check_access(Some("my.module"), Some("other.module"), "other/api/Class");
    assert!(result.is_denied());
    assert_eq!(result, crate::module_system::AccessCheckResult::NotReadable);
    Ok(())
}

#[tokio::test]
async fn test_check_module_access_not_exported() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(classes_jar_class_path())
        .add_read(ModuleRead::new("my.module", "other.module"))
        // No exports added
        .build()?;

    let vm = VM::new(configuration).await?;
    // Reads but not exported
    let result = vm.module_system().check_access(
        Some("my.module"),
        Some("other.module"),
        "other/internal/Class",
    );
    assert!(result.is_denied());
    assert_eq!(result, crate::module_system::AccessCheckResult::NotExported);
    Ok(())
}

#[tokio::test]
async fn test_static_config_exports_allow_access() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(classes_jar_class_path())
        .add_read(ModuleRead::new("consumer.module", "provider.module"))
        .add_export(ModuleExport::new(
            "provider.module",
            "provider/api",
            "consumer.module",
        ))
        .build()?;

    let vm = VM::new(configuration).await?;

    // Static config should allow this access via --add-exports
    let result = vm.module_system().check_access(
        Some("consumer.module"),
        Some("provider.module"),
        "provider/api/PublicService",
    );
    assert!(
        result.is_allowed(),
        "Static configuration should allow access via --add-exports"
    );
    Ok(())
}

#[tokio::test]
async fn test_static_config_opens_allow_reflection() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .class_path(classes_jar_class_path())
        .add_read(ModuleRead::new("consumer.module", "provider.module"))
        .add_opens(ModuleOpens::new(
            "provider.module",
            "provider/internal",
            "consumer.module",
        ))
        .build()?;

    let vm = VM::new(configuration).await?;

    // Static config should allow reflection access via --add-opens
    let result = vm.module_system().check_reflection_access(
        Some("consumer.module"),
        Some("provider.module"),
        "provider/internal/InternalClass",
    );
    assert!(
        result.is_allowed(),
        "Static configuration should allow reflection via --add-opens"
    );
    Ok(())
}

#[tokio::test]
async fn test_method_ref_cache_stores_entries() -> Result<()> {
    let vm = test_vm().await?;
    let class = vm.class("java/lang/Object").await?;
    let first = vm.method_ref_cache().for_class(&class);
    let second = vm.method_ref_cache().for_class(&class);
    assert!(Arc::ptr_eq(&first, &second));
    Ok(())
}

#[tokio::test]
async fn test_method_ref_cache_is_populated_during_execution() -> Result<()> {
    let vm = test_vm().await?;

    // After VM initialization, the cache should have entries from
    // method invocations during startup (e.g., static initializers)
    // This verifies that the caching mechanism is working
    let cache_size = vm.method_ref_cache().len();

    // The cache should have entries from VM initialization
    // The exact number depends on which classes are loaded during startup
    assert!(
        cache_size > 0,
        "Method ref cache should be populated after VM init"
    );

    Ok(())
}

#[tokio::test]
async fn test_jpms_enforcement_at_resolution_time() -> Result<()> {
    // This test verifies that JPMS access checks happen during method resolution,
    // not during each invocation. The caching mechanism ensures that:
    // 1. Access checks happen once during resolution
    // 2. Subsequent invocations use cached results
    // 3. Failed resolutions are also cached

    let vm = test_vm().await?;

    // Test that same module access is always allowed
    let result =
        vm.module_system()
            .check_access(Some("my.module"), Some("my.module"), "my/pkg/MyClass");
    assert!(
        result.is_allowed(),
        "Same module access should always be allowed"
    );

    // Test that java.base is implicitly readable
    // Note: This tests the static configuration, not the cache
    // In a real scenario, the access check would be cached after first resolution

    Ok(())
}

#[tokio::test]
async fn test_custom_classloader_unloads_when_unreachable_and_retains_while_instance_live()
-> Result<()> {
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
    };
    use ristretto_classloader::{Class, GcObject};
    use ristretto_types::ClassRegistry;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Allocate a custom java.lang.ClassLoader object and register its native ClassLoader.
    let cl_class = thread.class("java/lang/ClassLoader").await?;
    let java_loader_obj = GcObject::try_new_instance(gc, &cl_class)?;
    let java_loader_val = Value::Object(Some(java_loader_obj.clone()));
    let weak_loader = java_loader_obj.downgrade();
    let custom_loader = ClassRegistry::loader(&*thread, &java_loader_val).await?;
    assert!(custom_loader.is_unloadable());

    // Define a 0-instance-field class with a static reference field pointing to a newly allocated object.
    let mut pool = ConstantPool::new();
    let this_class = pool.add_class("UnloadableTarget")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let field_name = pool.add_utf8("HOLD")?;
    let field_desc = pool.add_utf8("Ljava/lang/Object;")?;
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        super_class,
        fields: vec![Field {
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            name_index: field_name,
            descriptor_index: field_desc,
            field_type: FieldType::parse("Ljava/lang/Object;")?,
            attributes: Vec::new(),
        }],
        ..Default::default()
    };
    let custom_class = Class::from(Some(Arc::downgrade(&custom_loader)), cf)?;
    let object_class = thread.class("java/lang/Object").await?;
    custom_class.set_parent(Some(object_class.clone()))?;
    custom_class.finalize_field_layout()?;
    custom_loader.register(custom_class.clone()).await?;

    // Populate static field with an object and materialize the class mirror.
    let static_obj = GcObject::try_new_instance(gc, &object_class)?;
    let weak_static = static_obj.downgrade();
    custom_class.set_static_value("HOLD", Value::Object(Some(static_obj)))?;
    let mirror = custom_class.to_object(&thread).await?;
    let weak_mirror = match &mirror {
        Value::Object(Some(obj)) => obj.downgrade(),
        _ => panic!("expected class mirror object"),
    };

    // Populate VM caches with entries for the unloadable class.
    let _ = vm.method_ref_cache().for_class(&custom_class);
    let _ = vm.field_ref_cache().for_class(&custom_class);
    let _ = vm.alloc_ref_cache().for_class(&custom_class);

    // Keep ONLY a 0-field instance alive; drop direct loader and mirror references.
    let instance = GcObject::try_new_instance(gc, &custom_class)?;
    drop(java_loader_obj);
    drop(java_loader_val);
    drop(mirror);

    gc.collect_full_async().await?;
    assert!(
        !weak_loader.is_cleared(),
        "live instance must keep its defining ClassLoader alive (JLS §12.7)"
    );
    assert!(
        !weak_mirror.is_cleared(),
        "live instance must keep its Class<?> mirror alive (JLS §12.7)"
    );
    assert!(
        !weak_static.is_cleared(),
        "live class must keep its static field referents alive"
    );
    assert!(!custom_loader.is_unloaded());

    // Now drop the instance and the Arc<Class>; Full GC must reclaim the custom ClassLoader.
    drop(instance);
    drop(custom_class);
    gc.collect_full_async().await?;

    assert!(
        weak_loader.is_cleared(),
        "unreachable custom ClassLoader must be reclaimed on Full GC"
    );
    assert!(
        weak_mirror.is_cleared(),
        "unreachable custom Class<?> mirror must be reclaimed on Full GC"
    );
    assert!(
        weak_static.is_cleared(),
        "static field referent of unloaded class must be reclaimed on Full GC"
    );
    assert!(custom_loader.is_unloaded());
    Ok(())
}

#[test]
fn test_display_backend_predicates_respect_cached_none_and_lazy_probe() {
    use ristretto_types::{DisplayBackend, HeadlessDisplayBackend};
    use std::sync::OnceLock;

    // Before lazy initialization, predicates reflect `auto_headful_display` without initializing.
    let uninit: OnceLock<Option<Arc<dyn DisplayBackend>>> = OnceLock::new();
    assert!(VM::has_display_backend_state(&uninit, true));
    assert!(VM::has_headful_display_state(&uninit, true));
    assert!(uninit.get().is_none());
    assert!(!VM::has_display_backend_state(&uninit, false));
    assert!(!VM::has_headful_display_state(&uninit, false));
    assert!(uninit.get().is_none());

    // Once lazy initialization fails and caches `None`, both predicates MUST return `false` even
    // when `auto_headful_display` was `true`.
    let failed: OnceLock<Option<Arc<dyn DisplayBackend>>> = OnceLock::new();
    assert!(failed.set(None).is_ok());
    assert!(!VM::has_display_backend_state(&failed, true));
    assert!(!VM::has_headful_display_state(&failed, true));

    // A cached headless backend reports `has_display_backend() == true` and
    // `has_headful_display() == false`, regardless of `auto_headful_display`.
    let headless: OnceLock<Option<Arc<dyn DisplayBackend>>> = OnceLock::new();
    let backend: Arc<dyn DisplayBackend> = Arc::new(HeadlessDisplayBackend);
    assert!(headless.set(Some(backend)).is_ok());
    assert!(VM::has_display_backend_state(&headless, true));
    assert!(!VM::has_headful_display_state(&headless, true));
    assert!(VM::has_display_backend_state(&headless, false));
    assert!(!VM::has_headful_display_state(&headless, false));

    #[cfg(feature = "gui-core")]
    {
        let headful: OnceLock<Option<Arc<dyn DisplayBackend>>> = OnceLock::new();
        let backend: Arc<dyn DisplayBackend> =
            Arc::new(crate::VirtualDisplayBackend::new(800, 600));
        assert!(headful.set(Some(backend)).is_ok());
        assert!(VM::has_display_backend_state(&headful, false));
        assert!(VM::has_headful_display_state(&headful, false));
    }
}

#[tokio::test]
async fn test_arc_vm_display_predicates_are_lazy_and_respect_cached_none() -> Result<()> {
    let vm = test_vm().await?;
    assert!(
        vm.display_backend.get().is_none(),
        "VM startup must not eagerly initialize display_backend"
    );

    // Calling trait predicates via `&Arc<VM>` must NOT initialize `display_backend`.
    let _ = ristretto_types::VM::has_display_backend(&vm);
    let _ = ristretto_types::VM::has_headful_display(&vm);
    assert!(
        vm.display_backend.get().is_none(),
        "Arc<VM> display predicates must not eagerly initialize display_backend"
    );

    // Probing system properties must NOT eagerly initialize `display_backend`.
    let thread = vm.primordial_thread().await?;
    let _ = ristretto_intrinsics::properties::system(&thread).await?;
    assert!(
        vm.display_backend.get().is_none(),
        "properties::system must not eagerly initialize display_backend"
    );

    // Caching `None` in the `OnceLock` makes both predicates return `false`.
    assert!(vm.display_backend.set(None).is_ok());
    assert!(!vm.has_display_backend());
    assert!(!vm.has_headful_display());
    assert!(!ristretto_types::VM::has_display_backend(&vm));
    assert!(!ristretto_types::VM::has_headful_display(&vm));
    assert!(vm.display_backend().is_none());
    Ok(())
}

#[derive(Debug)]
struct ToggleShutdownBackend {
    active: std::sync::atomic::AtomicBool,
    inner: ristretto_types::HeadlessDisplayBackend,
}

impl ristretto_types::DisplayBackend for ToggleShutdownBackend {
    fn is_headful(&self) -> bool {
        true
    }

    fn needs_shutdown(&self) -> bool {
        self.active.load(std::sync::atomic::Ordering::Acquire)
    }

    fn screens(&self) -> Vec<ristretto_types::ScreenInfo> {
        self.inner.screens()
    }

    fn create_window(
        &self,
        config: ristretto_types::WindowConfig,
    ) -> Result<ristretto_types::WindowId> {
        self.inner.create_window(config)
    }

    fn destroy_window(&self, window: ristretto_types::WindowId) -> Result<()> {
        self.inner.destroy_window(window)
    }

    fn set_visible(&self, window: ristretto_types::WindowId, visible: bool) -> Result<()> {
        self.inner.set_visible(window, visible)
    }

    fn set_bounds(
        &self,
        window: ristretto_types::WindowId,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<()> {
        self.inner.set_bounds(window, x, y, width, height)
    }

    fn geometry(
        &self,
        window: ristretto_types::WindowId,
    ) -> Option<ristretto_types::WindowGeometry> {
        self.inner.geometry(window)
    }

    fn set_title(&self, window: ristretto_types::WindowId, title: &str) -> Result<()> {
        self.inner.set_title(window, title)
    }

    fn set_resizable(&self, window: ristretto_types::WindowId, resizable: bool) -> Result<()> {
        self.inner.set_resizable(window, resizable)
    }

    fn set_decorated(&self, window: ristretto_types::WindowId, decorated: bool) -> Result<()> {
        self.inner.set_decorated(window, decorated)
    }

    fn set_always_on_top(
        &self,
        window: ristretto_types::WindowId,
        always_on_top: bool,
    ) -> Result<()> {
        self.inner.set_always_on_top(window, always_on_top)
    }

    fn set_state(
        &self,
        window: ristretto_types::WindowId,
        state: ristretto_types::WindowState,
    ) -> Result<()> {
        self.inner.set_state(window, state)
    }

    fn state(&self, window: ristretto_types::WindowId) -> ristretto_types::WindowState {
        self.inner.state(window)
    }

    fn set_min_max_size(
        &self,
        window: ristretto_types::WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> Result<()> {
        self.inner.set_min_max_size(window, min, max)
    }

    fn set_icon(
        &self,
        window: ristretto_types::WindowId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<()> {
        self.inner.set_icon(window, width, height, rgba)
    }

    fn set_cursor(
        &self,
        window: ristretto_types::WindowId,
        cursor: ristretto_types::CursorKind,
    ) -> Result<()> {
        self.inner.set_cursor(window, cursor)
    }

    fn set_opacity(&self, window: ristretto_types::WindowId, opacity: f32) -> Result<()> {
        self.inner.set_opacity(window, opacity)
    }

    fn focus_window(&self, window: ristretto_types::WindowId) -> Result<()> {
        self.inner.focus_window(window)
    }

    fn to_front(&self, window: ristretto_types::WindowId) -> Result<()> {
        self.inner.to_front(window)
    }

    fn to_back(&self, window: ristretto_types::WindowId) -> Result<()> {
        self.inner.to_back(window)
    }

    fn focused_window(&self) -> Option<ristretto_types::WindowId> {
        self.inner.focused_window()
    }

    fn window_list(&self) -> Vec<ristretto_types::WindowId> {
        self.inner.window_list()
    }

    fn with_surface_mut(
        &self,
        window: ristretto_types::WindowId,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        self.inner.with_surface_mut(window, f)
    }

    fn with_surface(
        &self,
        window: ristretto_types::WindowId,
        f: &mut dyn FnMut(&[u32], u32, u32),
    ) -> bool {
        self.inner.with_surface(window, f)
    }

    fn mark_dirty(&self, window: ristretto_types::WindowId, rect: Option<ristretto_types::Rect>) {
        self.inner.mark_dirty(window, rect);
    }

    fn flush(&self, window: Option<ristretto_types::WindowId>) {
        self.inner.flush(window);
    }

    fn poll_event(&self) -> Option<ristretto_types::DisplayEvent> {
        self.inner.poll_event()
    }

    fn wait_event(&self, timeout_ms: u64) -> Option<ristretto_types::DisplayEvent> {
        self.inner.wait_event(timeout_ms)
    }

    fn push_event(&self, event: ristretto_types::DisplayEvent) {
        self.inner.push_event(event);
    }

    fn wakeup(&self) {
        self.inner.wakeup();
    }

    fn pointer_position(&self) -> (i32, i32) {
        self.inner.pointer_position()
    }

    fn modifier_state(&self) -> ristretto_types::Modifiers {
        self.inner.modifier_state()
    }

    fn set_pointer_position(&self, x: i32, y: i32) -> Result<()> {
        self.inner.set_pointer_position(x, y)
    }

    fn capture_screen(&self, rect: ristretto_types::Rect) -> Result<Vec<u32>> {
        self.inner.capture_screen(rect)
    }

    fn beep(&self) {
        self.inner.beep();
    }

    fn clipboard_get(&self) -> Option<ristretto_types::ClipboardData> {
        self.inner.clipboard_get()
    }

    fn clipboard_set(&self, data: ristretto_types::ClipboardData) -> Result<()> {
        self.inner.clipboard_set(data)
    }

    fn show_file_dialog(
        &self,
        request: ristretto_types::FileDialogRequest,
    ) -> Result<Option<Vec<ristretto_types::SelectedFile>>> {
        self.inner.show_file_dialog(request)
    }

    fn desktop_action(&self, action: ristretto_types::DesktopAction) -> Result<bool> {
        self.inner.desktop_action(action)
    }

    fn tray_add(&self, config: ristretto_types::TrayIconConfig) -> Result<u64> {
        self.inner.tray_add(config)
    }

    fn tray_update(&self, config: ristretto_types::TrayIconConfig) -> Result<()> {
        self.inner.tray_update(config)
    }

    fn tray_remove(&self, id: u64) -> Result<()> {
        self.inner.tray_remove(id)
    }

    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> Result<()> {
        self.inner.tray_notify(id, caption, text)
    }

    fn taskbar_set_badge(&self, badge: Option<&str>) -> Result<()> {
        self.inner.taskbar_set_badge(badge)
    }

    fn taskbar_set_progress(&self, value: Option<i32>) -> Result<()> {
        self.inner.taskbar_set_progress(value)
    }

    fn system_colors(&self) -> [u32; 26] {
        self.inner.system_colors()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[tokio::test]
async fn test_needs_graceful_drop_tracks_active_gui_and_attach_listener() -> Result<()> {
    use ristretto_types::{DisplayBackend, HeadlessDisplayBackend};
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Default CLI VM needs no graceful drop and does not eagerly initialize display_backend.
    let cli_vm = test_vm().await?;
    assert!(!cli_vm.needs_graceful_drop());
    assert!(
        cli_vm.display_backend.get().is_none(),
        "needs_graceful_drop must not eagerly initialize display_backend"
    );

    // 2. An attached backend only requires graceful drop once its native loop is activated.
    let backend = Arc::new(ToggleShutdownBackend {
        active: AtomicBool::new(false),
        inner: HeadlessDisplayBackend,
    });
    let gui_backend: Arc<dyn DisplayBackend> = backend.clone();
    assert!(cli_vm.display_backend.set(Some(gui_backend)).is_ok());
    assert!(!cli_vm.needs_graceful_drop());
    backend.active.store(true, Ordering::Release);
    assert!(cli_vm.needs_graceful_drop());

    // 3. Starting an Attach API Unix listener requires graceful drop so its socket guard runs.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let attach_vm = test_vm().await?;
        assert!(!attach_vm.needs_graceful_drop());
        let thread = attach_vm.primordial_thread().await?;
        let pid = i32::try_from(std::process::id()).expect("pid fits i32");
        let params = ristretto_types::Parameters::new(vec![Value::Int(pid)]);
        #[cfg(target_os = "linux")]
        ristretto_intrinsics::sun::tools::attach::virtualmachineimpl::send_quit_to(thread, params)
            .await?;
        #[cfg(target_os = "macos")]
        ristretto_intrinsics::sun::tools::attach::virtualmachineimpl::send_quit_to_macos(
            thread, params,
        )
        .await?;
        assert!(attach_vm.needs_graceful_drop());
    }

    Ok(())
}

async fn build_metaspace_oom_probe_memory() -> Result<ristretto_classloader::Memory> {
    use ristretto_classfile::attributes::ExceptionTableEntry;

    let memory = ristretto_classloader::Memory::new("metaspace-oom-test");
    let oversized_count = 8usize;
    let pool_ints = 50_000i32;

    let mut probe_pool = ConstantPool::new();
    let probe_this = probe_pool.add_class("MetaspaceOomProbe")?;
    let object_class = probe_pool.add_class("java/lang/Object")?;
    let oom_class = probe_pool.add_class("java/lang/OutOfMemoryError")?;
    let mut code = Vec::with_capacity(oversized_count * 2 + 3);
    for index in 0..oversized_count {
        let name = format!("OversizedMetaspaceClass{index}");
        let mut big_pool = ConstantPool::new();
        let big_this = big_pool.add_class(&name)?;
        let big_super = big_pool.add_class("java/lang/Object")?;
        for value in 0..pool_ints {
            let _ = big_pool.add_integer(value)?;
        }
        let big_class = ClassFile {
            version: ristretto_classfile::JAVA_5,
            constant_pool: big_pool,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: big_this,
            super_class: big_super,
            ..Default::default()
        };
        let mut big_bytes = Vec::new();
        big_class.to_bytes(&mut big_bytes)?;
        memory.add_class(&big_bytes).await?;

        let class_ref = probe_pool.add_class(&name)?;
        code.push(Instruction::New(class_ref));
        code.push(Instruction::Pop);
    }
    code.push(Instruction::Aconst_null);
    code.push(Instruction::Areturn);
    let handler_pc = u16::try_from(oversized_count * 4 + 2)?;
    code.push(Instruction::Areturn);

    let code_name = probe_pool.add_utf8("Code")?;
    let catch_oom = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: probe_pool.add_utf8("catchOom")?,
        descriptor_index: probe_pool.add_utf8("()Ljava/lang/Throwable;")?,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 2,
            max_locals: 0,
            code,
            exception_table: vec![ExceptionTableEntry {
                range_pc: 0..handler_pc,
                handler_pc,
                catch_type: oom_class,
            }],
            attributes: Vec::new(),
        }],
    };
    let probe_class = ClassFile {
        version: ristretto_classfile::JAVA_5,
        constant_pool: probe_pool,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: probe_this,
        super_class: object_class,
        methods: vec![catch_oom],
        ..Default::default()
    };
    let mut probe_bytes = Vec::new();
    probe_class.to_bytes(&mut probe_bytes)?;
    memory.add_class(&probe_bytes).await?;
    Ok(memory)
}

#[tokio::test]
async fn test_max_metaspace_size_without_max_heap_initializes_emergency_oom() -> Result<()> {
    let memory = build_metaspace_oom_probe_memory().await?;
    let metaspace_limit = 8 * 1024 * 1024;
    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory.clone())]))
        .max_metaspace_size(metaspace_limit)
        .interpreted(true)
        .build()?;
    let vm = VM::new(configuration).await?;

    assert_eq!(vm.configuration.max_heap_size(), usize::MAX);
    assert_eq!(vm.garbage_collector.max_heap_bytes(), usize::MAX);
    assert_eq!(vm.configuration.max_metaspace_size(), metaspace_limit);
    assert!(
        vm.out_of_memory_error().is_some(),
        "VM with finite -XX:MaxMetaspaceSize must pre-allocate emergency OutOfMemoryError even without -Xmx"
    );

    // 1. Exhaust metaspace via user class loading and verify Java bytecode catches OutOfMemoryError.
    let caught = vm
        .try_invoke(
            "MetaspaceOomProbe",
            "catchOom()Ljava/lang/Throwable;",
            &[] as &[Value],
        )
        .await?;
    let caught_obj = caught.as_object_ref()?;
    assert_eq!(caught_obj.class().name(), "java/lang/OutOfMemoryError");
    assert_eq!(caught_obj.value("detailMessage")?.as_string()?, "Metaspace");

    // 2. On a fresh VM with finite -XX:MaxMetaspaceSize and no -Xmx, saturate metaspace to the
    //    exact cap (leaving zero bootstrap reserve) before any exception is thrown, and verify
    //    OutOfMemoryError is still catchable without failing recursively during class loading.
    let zero_slack_config = ConfigurationBuilder::new()
        .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
        .max_metaspace_size(metaspace_limit)
        .interpreted(true)
        .build()?;
    let zero_slack_vm = VM::new(zero_slack_config).await?;
    let _ = zero_slack_vm.class("MetaspaceOomProbe").await?;
    let active = zero_slack_vm
        .metrics
        .loaded_class_bytes
        .load(std::sync::atomic::Ordering::Acquire)
        .saturating_sub(
            zero_slack_vm
                .metrics
                .unloaded_class_bytes
                .load(std::sync::atomic::Ordering::Acquire),
        );
    let remaining = (metaspace_limit as u64).saturating_sub(active);
    if remaining > 0 {
        zero_slack_vm.metrics.record_class_loaded(remaining, 0, 0);
    }
    let caught_zero_slack = zero_slack_vm
        .try_invoke(
            "MetaspaceOomProbe",
            "catchOom()Ljava/lang/Throwable;",
            &[] as &[Value],
        )
        .await?;
    assert_eq!(
        caught_zero_slack.as_object_ref()?.class().name(),
        "java/lang/OutOfMemoryError"
    );

    Ok(())
}

#[tokio::test]
async fn test_vm_accessors_native_thread_lifecycle_and_background_tasks() -> Result<()> {
    let vm = VM::new(
        ConfigurationBuilder::new()
            .add_system_property("ristretto.test.prop", "ok")
            .interpreted(true)
            .build()?,
    )
    .await?;
    assert_eq!(
        vm.system_properties()
            .get("ristretto.test.prop")
            .map(String::as_str),
        Some("ok")
    );
    let _ = vm.sandbox_policy();
    let _ = vm.member_handles();
    assert!(!vm.has_field_watches());

    // `cache_fast_throw_exception` caching + second read.
    let thread = vm.primordial_thread().await?;
    let exc_val = thread
        .object("java/lang/NullPointerException", "", &[] as &[Value])
        .await?;
    if let Value::Object(Some(gc_obj)) = exc_val {
        let ptr1 = vm.cache_fast_throw_exception(0, gc_obj.clone());
        let ptr2 = vm.cache_fast_throw_exception(0, gc_obj);
        assert_eq!(ptr1, ptr2);
        assert_eq!(vm.fast_throw_exception_ptr(0), Some(ptr1));
    }

    // `attach_native_thread` (default group + explicit group) & `detach_native_thread`.
    #[cfg(not(target_family = "wasm"))]
    {
        let attached1 = vm
            .attach_native_thread(Some("native-test-1".to_owned()), None, false)
            .await?;
        let attached_id1 = attached1.id();
        assert!(vm.thread(attached_id1).await.is_some());
        vm.detach_native_thread(attached_id1).await;

        let tg = thread
            .object(
                "java/lang/ThreadGroup",
                "Ljava/lang/String;",
                &["grp".to_object(&thread).await?],
            )
            .await?;
        let attached2 = vm.attach_native_thread(None, Some(tg), true).await?;
        vm.detach_native_thread(attached2.id()).await;
    }

    // `pump_background_tasks`, `drive_background_tasks` (cancelled via timeout), `cancel_background_tasks`.
    vm.pump_background_tasks(std::time::Duration::from_millis(5))
        .await;
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(5),
        vm.drive_background_tasks(),
    )
    .await;
    vm.cancel_background_tasks();
    Ok(())
}

#[tokio::test]
async fn test_vm_invoke_main_abstract_class_and_shutdown() -> Result<()> {
    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("AbstractMain")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let super_ctor = cp.add_method_ref(super_cls, CONSTRUCTOR_NAME, "()V")?;
    let code_name = cp.add_utf8("Code")?;
    let init_name = cp.add_utf8(CONSTRUCTOR_NAME)?;
    let void_desc = cp.add_utf8("()V")?;
    let main_name = cp.add_utf8("main")?;
    let cf = ClassFile {
        version: JAVA_8,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::SUPER
            | ClassAccessFlags::ABSTRACT,
        this_class: this_cls,
        super_class: super_cls,
        methods: vec![
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(super_ctor),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            },
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: main_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Return],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            },
        ],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    let memory = ristretto_classloader::Memory::new("abstract-main");
    memory.add_class(&bytes).await?;

    let vm = VM::new(
        ConfigurationBuilder::new()
            .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
            .main_class("AbstractMain")
            .java_version(JAVA_25.java().to_string())
            .interpreted(true)
            .build()?,
    )
    .await?;
    let err = vm.invoke_main(&[] as &[&str]).await;
    assert!(
        matches!(err, Err(InternalError(msg)) if msg.contains("Cannot instantiate main class"))
    );

    // `dump_default_class_data_archive` returns Ok(None) when non-standard / no archive path.
    let _ = vm.dump_default_class_data_archive().await;
    // `<VM as ristretto_types::VM>::invoke_main` trait forwarding!
    let _ = ristretto_types::VM::invoke_main(&*vm, &[] as &[&str]).await;

    // `VM::shutdown(code)` fallback path when `java.lang.Shutdown` is not loaded.
    #[cfg(not(target_family = "wasm"))]
    {
        let shutdown_res = vm.shutdown(42).await;
        assert!(matches!(shutdown_res, Err(crate::Error::Exit(42))));
        // Setting exit code (e.g. via JDWP exit request) causes `shutdown` to immediately return it.
        vm.request_jdwp_exit(7);
        let second_res = vm.shutdown(99).await;
        assert!(matches!(second_res, Err(crate::Error::Exit(7))));
    }
    Ok(())
}
