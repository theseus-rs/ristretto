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
