use super::loading::{
    BUILTIN_CLASSLOADER_NAMES, is_builtin_class_loader, is_platform_or_ext_class_loader,
};
use super::*;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{
    CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags,
    FieldType, JAVA_8, JAVA_17, Method, MethodAccessFlags, Version,
};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_types::Error::JavaError;
use ristretto_types::JavaError::{ClassNotFoundException, NullPointerException};
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[test]
fn test_internal_name_from_mirror() {
    for (mirror, internal) in [
        ("ordinary.0x000000000000002a", "ordinary/0x000000000000002a"),
        ("ordinary/0x000000000000002a", "ordinary+0x000000000000002a"),
        ("Generated+0xbar", "Generated+0xbar"),
        (
            "[Lordinary.0x000000000000002a;",
            "[Lordinary/0x000000000000002a;",
        ),
        (
            "[Lordinary/0x000000000000002a;",
            "[Lordinary+0x000000000000002a;",
        ),
        (
            "[[Lpkg.Generated/0x000000000000002a;",
            "[[Lpkg/Generated+0x000000000000002a;",
        ),
        ("[[I", "[[I"),
        (
            "pkg.😀.Generated/0x000000000000002a",
            "pkg/😀/Generated+0x000000000000002a",
        ),
    ] {
        assert_eq!(internal_name_from_mirror(mirror.to_string()), internal);
    }
}

#[tokio::test]
async fn test_desired_assertion_status_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let result = desired_assertion_status_0(thread, Parameters::new(vec![class_object])).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_for_name_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "java.lang.String".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_npe() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = Value::Object(None);
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await;
    assert!(matches!(
        result,
        Err(JavaError(NullPointerException(Some(_))))
    ));
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_class_not_found() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await;
    assert!(matches!(result, Err(JavaError(ClassNotFoundException(_)))));
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_primitive_class_not_found() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "int".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await;
    assert!(matches!(result, Err(JavaError(ClassNotFoundException(_)))));
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_java9_app() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread
        .class("jdk.internal.loader.ClassLoaders$AppClassLoader")
        .await?;
    assert!(is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_java9_platform() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread
        .class("jdk.internal.loader.ClassLoaders$PlatformClassLoader")
        .await?;
    assert!(is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_java9_builtin_base() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread
        .class("jdk.internal.loader.BuiltinClassLoader")
        .await?;
    assert!(is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_java8_app() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let class = thread.class("sun.misc.Launcher$AppClassLoader").await?;
    assert!(is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_java8_ext() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let class = thread.class("sun.misc.Launcher$ExtClassLoader").await?;
    assert!(is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_custom_returns_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // URLClassLoader is not a built-in classloader
    let class = thread.class("java.net.URLClassLoader").await?;
    assert!(!is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_builtin_class_loader_base_classloader_returns_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // java.lang.ClassLoader itself is not a built-in classloader
    let class = thread.class("java.lang.ClassLoader").await?;
    assert!(!is_builtin_class_loader(&class)?);
    Ok(())
}

#[tokio::test]
async fn test_is_platform_or_ext_class_loader_java9() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let platform = thread
        .class("jdk.internal.loader.ClassLoaders$PlatformClassLoader")
        .await?;
    let app = thread
        .class("jdk.internal.loader.ClassLoaders$AppClassLoader")
        .await?;
    let url = thread.class("java.net.URLClassLoader").await?;
    assert!(is_platform_or_ext_class_loader(&platform)?);
    assert!(!is_platform_or_ext_class_loader(&app)?);
    assert!(!is_platform_or_ext_class_loader(&url)?);
    Ok(())
}

#[tokio::test]
async fn test_is_platform_or_ext_class_loader_java8() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let ext = thread.class("sun.misc.Launcher$ExtClassLoader").await?;
    let app = thread.class("sun.misc.Launcher$AppClassLoader").await?;
    assert!(is_platform_or_ext_class_loader(&ext)?);
    assert!(!is_platform_or_ext_class_loader(&app)?);
    Ok(())
}

#[test]
fn test_builtin_classloader_names_constant() {
    // Verify the constant contains expected entries for both Java 8 and 9+
    assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"jdk/internal/loader/BuiltinClassLoader"));
    assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"jdk/internal/loader/ClassLoaders$AppClassLoader"));
    assert!(
        BUILTIN_CLASSLOADER_NAMES.contains(&"jdk/internal/loader/ClassLoaders$PlatformClassLoader")
    );
    assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"sun/misc/Launcher$AppClassLoader"));
    assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"sun/misc/Launcher$ExtClassLoader"));
    // Bootstrap classloader is null per JVMS §5.3.1, so should NOT be listed
    assert!(
        !BUILTIN_CLASSLOADER_NAMES
            .iter()
            .any(|n| n.contains("BootClassLoader"))
    );
}

async fn test_for_name_0_with_version(
    version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
) -> Result<()> {
    let (_vm, thread) = version_thread.await?;
    let object = "java.lang.String".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_java8() -> Result<()> {
    Box::pin(test_for_name_0_with_version(crate::test::java8_thread())).await
}

#[tokio::test]
async fn test_for_name_0_java11() -> Result<()> {
    Box::pin(test_for_name_0_with_version(crate::test::java11_thread())).await
}

#[tokio::test]
async fn test_for_name_0_java17() -> Result<()> {
    Box::pin(test_for_name_0_with_version(crate::test::java17_thread())).await
}

#[tokio::test]
async fn test_for_name_0_java21() -> Result<()> {
    Box::pin(test_for_name_0_with_version(crate::test::java21_thread())).await
}

#[tokio::test]
async fn test_for_name_0_java25() -> Result<()> {
    Box::pin(test_for_name_0_with_version(crate::test::java25_thread())).await
}

async fn test_for_name_0_no_init_with_version(
    version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
) -> Result<()> {
    let (_vm, thread) = version_thread.await?;
    let object = "java.lang.StringBuilder".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(false),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "java.lang.StringBuilder");
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_no_init_java8() -> Result<()> {
    Box::pin(test_for_name_0_no_init_with_version(
        crate::test::java8_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_no_init_java11() -> Result<()> {
    Box::pin(test_for_name_0_no_init_with_version(
        crate::test::java11_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_no_init_java17() -> Result<()> {
    Box::pin(test_for_name_0_no_init_with_version(
        crate::test::java17_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_no_init_java21() -> Result<()> {
    Box::pin(test_for_name_0_no_init_with_version(
        crate::test::java21_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_no_init_java25() -> Result<()> {
    Box::pin(test_for_name_0_no_init_with_version(
        crate::test::java25_thread(),
    ))
    .await
}

async fn test_for_name_0_array_with_version(
    version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
) -> Result<()> {
    let (_vm, thread) = version_thread.await?;
    let object = "[Ljava.lang.String;".to_object(&thread).await?;
    let parameters = Parameters::new(vec![
        object,
        Value::from(true),
        Value::Object(None),
        Value::Object(None),
    ]);
    let result = for_name_0(thread, parameters).await?;
    assert!(result.is_some());
    Ok(())
}

#[tokio::test]
async fn test_for_name_0_array_java8() -> Result<()> {
    Box::pin(test_for_name_0_array_with_version(
        crate::test::java8_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_array_java11() -> Result<()> {
    Box::pin(test_for_name_0_array_with_version(
        crate::test::java11_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_array_java17() -> Result<()> {
    Box::pin(test_for_name_0_array_with_version(
        crate::test::java17_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_array_java21() -> Result<()> {
    Box::pin(test_for_name_0_array_with_version(
        crate::test::java21_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_for_name_0_array_java25() -> Result<()> {
    Box::pin(test_for_name_0_array_with_version(
        crate::test::java25_thread(),
    ))
    .await
}

#[tokio::test]
async fn test_get_class_access_flags_raw_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_class_access_flags_raw_0(thread, parameters).await?;
    let access_flags = result.expect("access_flags").as_i32()?;
    assert_eq!(access_flags, 49);
    Ok(())
}

#[tokio::test]
async fn test_get_class_file_version_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Object").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_class_file_version_0(thread, parameters).await?;
    let version = result.expect("version").as_i32()?;
    assert_eq!(version, i32::from(Version::Java25 { minor: 0 }.major()));
    Ok(())
}

#[tokio::test]
async fn test_get_component_type() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let class = thread.class("[I").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_component_type(thread.clone(), parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "int");
    drop(class_object);

    let class = thread
        .class("[Ljava/util/concurrent/ConcurrentHashMap$Segment;")
        .await?;
    let class_object = class.to_object(&thread).await?;
    let result = get_component_type(thread, Parameters::new(vec![class_object])).await?;
    let component = result.expect("component class");
    let component = component.as_object_ref()?;
    assert_eq!(
        component.value("name")?.as_string()?,
        "java.util.concurrent.ConcurrentHashMap$Segment"
    );
    Ok(())
}

#[tokio::test]
async fn test_get_component_type_null() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_component_type(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_constant_pool_0() -> Result<()> {
    let (vm, thread) = crate::test::java8_thread().await?;
    // This test only applies to Java 8 where sun.reflect.ConstantPool exists
    if vm.java_major_version() > JAVA_8.java() {
        // sun.reflect.ConstantPool doesn't exist in Java 9+
        return Ok(());
    }
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let constant_pool = get_constant_pool_0(thread, parameters)
        .await?
        .expect("constant pool");
    let constant_pool = constant_pool.as_object_ref()?;
    let class_object = constant_pool.value("constantPoolOop")?;
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name, "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_get_constant_pool_1() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let constant_pool = get_constant_pool_1(thread, parameters)
        .await?
        .expect("constant pool");
    let constant_pool = constant_pool.as_object_ref()?;
    let class_object = constant_pool.value("constantPoolOop")?;
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name, "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_get_declared_classes_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let value = get_declared_classes_0(thread, parameters)
        .await?
        .expect("interfaces");
    let (class, values) = value.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/Class;");
    let mut class_names = Vec::new();
    for value in &values {
        let object = value.as_object_ref()?;
        let class_name = object.value("name")?;
        let class_name = class_name.as_string()?;
        class_names.push(class_name);
    }
    assert_eq!(
        class_names,
        vec!["java.lang.String$CaseInsensitiveComparator",]
    );
    Ok(())
}

#[tokio::test]
async fn test_get_declared_constructors_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object, Value::from(false)]);
    let value = get_declared_constructors_0(thread, parameters)
        .await?
        .expect("constructors");
    let (class, values) = value.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/reflect/Constructor;");
    assert_eq!(2, values.len());
    Ok(())
}

#[tokio::test]
async fn test_get_declared_fields_0() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object, Value::from(false)]);
    let value = get_declared_fields_0(thread, parameters)
        .await?
        .expect("fields");
    let (class, values) = value.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/reflect/Field;");
    let mut signatures = Vec::new();
    for value in values {
        let result = vm
            .invoke(
                "java.lang.reflect.Field",
                "toString()Ljava/lang/String;",
                &[value],
            )
            .await?;
        let signature = result.expect("string").as_string()?;
        signatures.push(signature);
    }
    signatures.sort();
    assert_eq!(
        signatures,
        vec![
            "private final int java.lang.Integer.value",
            "private static final long java.lang.Integer.serialVersionUID",
            "public static final int java.lang.Integer.BYTES",
            "public static final int java.lang.Integer.MAX_VALUE",
            "public static final int java.lang.Integer.MIN_VALUE",
            "public static final int java.lang.Integer.SIZE",
            "public static final java.lang.Class java.lang.Integer.TYPE",
            "static final byte[] java.lang.Integer.digits",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn test_get_declared_methods_0() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Boolean").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object, Value::from(false)]);
    let value = get_declared_methods_0(thread, parameters)
        .await?
        .expect("methods");
    let (class, values) = value.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/reflect/Method;");
    let mut method_names = Vec::new();
    for value in values {
        let result = vm
            .invoke(
                "java.lang.reflect.Method",
                "getName()Ljava/lang/String;",
                &[value],
            )
            .await?;
        let method_name = result.expect("string").as_string()?;
        method_names.push(method_name);
    }
    method_names.sort();
    assert_eq!(
        method_names,
        vec![
            "booleanValue",
            "compare",
            "compareTo",
            "compareTo",
            "describeConstable",
            "equals",
            "getBoolean",
            "hashCode",
            "hashCode",
            "logicalAnd",
            "logicalOr",
            "logicalXor",
            "parseBoolean",
            "toString",
            "toString",
            "valueOf",
            "valueOf",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn test_get_declaring_class_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object(
            "java.util.HashMap$Node",
            "ILjava/lang/Object;Ljava/lang/Object;Ljava/util/HashMap$Node;",
            &[
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ],
        )
        .await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_declaring_class_0(thread, parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "java.util.HashMap");
    Ok(())
}

#[tokio::test]
async fn test_get_declaring_class_0_primitive() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_declaring_class_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_declaring_class_0_non_inner() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_declaring_class_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_generic_signature_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // java.util.ArrayList has a generic signature
    let class = thread.class("java.util.ArrayList").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_generic_signature_0(thread, parameters).await?;
    let signature = result.expect("signature");
    let signature = signature.as_string()?;
    // ArrayList<E> implements List<E>, etc.
    assert!(signature.contains("<E:Ljava/lang/Object;>"));
    Ok(())
}

#[tokio::test]
async fn test_get_generic_signature_0_no_signature() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // java.lang.Object has no generic signature
    let class = thread.class("java.lang.Object").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_generic_signature_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_interfaces_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let value = get_interfaces_0(thread, parameters)
        .await?
        .expect("interfaces");
    let (class, values) = value.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/Class;");
    let mut class_names = Vec::new();
    for value in &values {
        let object = value.as_object_ref()?;
        let class_name = object.value("name")?;
        let class_name = class_name.as_string()?;
        class_names.push(class_name);
    }
    assert_eq!(
        class_names,
        vec![
            "java.io.Serializable",
            "java.lang.Comparable",
            "java.lang.CharSequence",
            "java.lang.constant.Constable",
            "java.lang.constant.ConstantDesc"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn test_get_modifiers() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_modifiers(thread, parameters).await?;
    let modifiers = result.expect("modifiers").as_i32()?;
    assert_eq!(modifiers, 17);
    Ok(())
}

#[tokio::test]
async fn test_get_name_0() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_name_0(thread, parameters).await?;
    let class_name = result.expect("object").as_string()?;
    assert_eq!(class_name.as_str(), "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_get_nest_host_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object.clone()]);
    let result = get_nest_host_0(thread, parameters).await?;
    let host_class = result.expect("class");
    let host_class = host_class.as_object_ref()?;
    let class_name = host_class.value("name")?.as_string()?;
    // java.lang.String is its own nest host
    assert_eq!(class_name.as_str(), "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_get_nest_members_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_nest_members_0(thread, parameters).await?;
    let members = result.expect("members");
    let (class, values) = members.as_class_vec_ref()?;
    assert_eq!(class.name(), "[Ljava/lang/Class;");
    // At least the class itself should be in the nest members
    assert_ne!(values, [] as [Value; 0]);
    Ok(())
}

#[tokio::test]
async fn test_get_permitted_subclasses_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_permitted_subclasses_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_primitive_class() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "int".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_primitive_class(thread, parameters).await?;
    let class_object = result.expect("class");
    let class_object = class_object.as_object_ref()?;
    let class_name = class_object.value("name")?.as_string()?;
    assert_eq!(class_name.as_str(), "int");
    Ok(())
}

#[tokio::test]
async fn test_get_protection_domain_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_protection_domain_0(thread, parameters).await?;
    // Classes loaded by the bootstrap loader return null
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_protection_domain_0_with_code_source() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let vm = thread.vm()?;
    let class_loader_lock = vm.class_loader();
    let class_loader = class_loader_lock.read().await;

    let mut class_file = create_mock_record_class_file(
        "MockRecord",
        "java/lang/Record",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
        true,
    )?;
    class_file.code_source_url = Some("file:/test/classes/".to_string());
    let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
    class_loader.register(class.clone()).await?;

    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let result = get_protection_domain_0(thread, parameters).await?;
    let protection_domain = result.expect("protection domain");
    assert!(!protection_domain.is_null());
    Ok(())
}

#[tokio::test]
async fn test_get_raw_annotations() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let value = get_raw_annotations(thread, parameters)
        .await?
        .expect("bytes");
    let bytes = value.as_byte_vec_ref()?;
    assert_eq!(*bytes, [0, 0]);
    Ok(())
}

#[tokio::test]
async fn test_get_raw_type_annotations() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![class_object]);
    let value = get_raw_type_annotations(thread, parameters)
        .await?
        .expect("bytes");
    let bytes = value.as_byte_vec_ref()?;
    assert_eq!(*bytes, [0, 0]);
    Ok(())
}

fn create_record_component_class_file() -> Result<ClassFile<'static>> {
    let mut cp = ConstantPool::new();
    let class_name_idx = cp.add_class("java/lang/reflect/RecordComponent")?;
    let super_class_idx = cp.add_class("java/lang/Object")?;

    let class_desc_str = "Ljava/lang/Class;";
    let string_desc_str = "Ljava/lang/String;";
    let method_desc_str = "Ljava/lang/reflect/Method;";
    let byte_array_desc_str = "[B";

    let class_desc_utf8 = cp.add_utf8(class_desc_str)?;
    let string_desc_utf8 = cp.add_utf8(string_desc_str)?;
    let method_desc_utf8 = cp.add_utf8(method_desc_str)?;
    let byte_array_desc_utf8 = cp.add_utf8(byte_array_desc_str)?;

    // Field: clazz (Class)
    let clazz_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("clazz")?,
        descriptor_index: class_desc_utf8,
        field_type: FieldType::parse(class_desc_str)?,
        attributes: vec![],
    };

    // Field: name (String)
    let name_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("name")?,
        descriptor_index: string_desc_utf8,
        field_type: FieldType::parse(string_desc_str)?,
        attributes: vec![],
    };

    // Field: type (Class)
    let type_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("type")?,
        descriptor_index: class_desc_utf8,
        field_type: FieldType::parse(class_desc_str)?,
        attributes: vec![],
    };

    // Field: accessor (Method)
    let accessor_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("accessor")?,
        descriptor_index: method_desc_utf8,
        field_type: FieldType::parse(method_desc_str)?,
        attributes: vec![],
    };

    // Field: signature (String)
    let signature_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("signature")?,
        descriptor_index: string_desc_utf8,
        field_type: FieldType::parse(string_desc_str)?,
        attributes: vec![],
    };

    // Field: annotations (byte[])
    let annotations_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("annotations")?,
        descriptor_index: byte_array_desc_utf8,
        field_type: FieldType::parse(byte_array_desc_str)?,
        attributes: vec![],
    };

    // Field: typeAnnotations (byte[])
    let type_annotations_field = Field {
        access_flags: FieldAccessFlags::PRIVATE,
        name_index: cp.add_utf8("typeAnnotations")?,
        descriptor_index: byte_array_desc_utf8,
        field_type: FieldType::parse(byte_array_desc_str)?,
        attributes: vec![],
    };

    // Simple no-arg constructor (just return)
    let code = vec![Instruction::Return];
    let code_attr = Attribute::Code {
        name_index: cp.add_utf8("Code")?,
        max_stack: 1,
        max_locals: 1,
        code,
        exception_table: vec![],
        attributes: vec![],
    };

    let init_method = Method {
        access_flags: MethodAccessFlags::PRIVATE,
        name_index: cp.add_utf8(CONSTRUCTOR_NAME)?,
        descriptor_index: cp.add_utf8("()V")?,
        attributes: vec![code_attr],
    };

    Ok(ClassFile {
        version: JAVA_17,
        constant_pool: cp,
        this_class: class_name_idx,
        super_class: super_class_idx,
        fields: vec![
            clazz_field,
            name_field,
            type_field,
            accessor_field,
            signature_field,
            annotations_field,
            type_annotations_field,
        ],
        methods: vec![init_method],
        ..Default::default()
    })
}

fn create_mock_record_class_file(
    class_name: &str,
    super_class_name: &str,
    access_flags: ClassAccessFlags,
    include_record_attribute: bool,
) -> Result<ClassFile<'static>> {
    let mut constant_pool = ConstantPool::new();
    let this_class_idx = constant_pool.add_class(class_name)?;
    let super_class_idx = constant_pool.add_class(super_class_name)?;

    let mut attributes = Vec::new();
    if include_record_attribute {
        let name_idx = constant_pool.add_utf8("id")?;
        let descriptor_idx = constant_pool.add_utf8("I")?;
        let name_second_idx = constant_pool.add_utf8("name")?;
        let descriptor_second_idx = constant_pool.add_utf8("Ljava/lang/String;")?;

        attributes.push(Attribute::Record {
            name_index: constant_pool.add_utf8("Record")?,
            records: vec![
                ristretto_classfile::attributes::Record {
                    name_index: name_idx,
                    descriptor_index: descriptor_idx,
                    attributes: vec![],
                },
                ristretto_classfile::attributes::Record {
                    name_index: name_second_idx,
                    descriptor_index: descriptor_second_idx,
                    attributes: vec![],
                },
            ],
        });
    }

    Ok(ClassFile {
        version: JAVA_17,
        constant_pool,
        access_flags,
        this_class: this_class_idx,
        super_class: super_class_idx,
        attributes,
        ..Default::default()
    })
}

#[tokio::test]
async fn test_get_record_components_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let record_superclass = thread.class("java/lang/Record").await?;
    let vm = thread.vm()?;
    let class_loader_lock = vm.class_loader();
    let class_loader = class_loader_lock.read().await;

    // 1. Define java.lang.reflect.RecordComponent class
    let class_file = create_record_component_class_file()?;
    let rc_class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
    class_loader.register(rc_class.clone()).await?;

    // 2. Construct valid MockRecord class (final, extends java/lang/Record, has Record attribute)
    let class_file = create_mock_record_class_file(
        "MockRecord",
        "java/lang/Record",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
        true,
    )?;
    let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
    class.set_parent(Some(record_superclass))?;
    class_loader.register(class.clone()).await?;
    drop(class_loader);

    // Verify isRecord0 returns true
    let class_object = class.to_object(&thread).await?;
    let is_record =
        is_record_0(thread.clone(), Parameters::new(vec![class_object.clone()])).await?;
    assert_eq!(is_record, Some(Value::from(true)));

    // Test getRecordComponents
    let parameters = Parameters::new(vec![class_object]);
    let result = get_record_components_0(thread.clone(), parameters).await?;

    let components = result.expect("components");
    let (_class, values) = components.as_class_vec_ref()?;

    assert_eq!(values.len(), 2);
    let [first_component, second_component] = &*values else {
        panic!("expected exactly two record components");
    };

    // Verify first component (id)
    let comp1 = first_component.as_object_ref()?;
    let name_val = comp1.value("name")?;
    assert_eq!(name_val.as_string()?, "id");
    let type_val = comp1.value("type")?;
    let type_object = type_val.as_object_ref()?;
    let type_name = type_object.value("name")?.as_string()?;
    assert_eq!(type_name, "int");

    // Verify second component (name)
    let comp2 = second_component.as_object_ref()?;
    assert_eq!(comp2.value("name")?.as_string()?, "name");
    let type_val2 = comp2.value("type")?;
    let type_obj2 = type_val2.as_object_ref()?;
    let type_name2 = type_obj2.value("name")?.as_string()?;
    assert_eq!(type_name2, "java.lang.String");

    Ok(())
}

#[tokio::test]
async fn test_get_signers() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("java.lang.String").await?;
    let class_object = class.to_object(&thread).await?;
    let result = get_signers(thread, Parameters::new(vec![class_object])).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_simple_binary_name_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object(
            "java.util.HashMap$Node",
            "ILjava/lang/Object;Ljava/lang/Object;Ljava/util/HashMap$Node;",
            &[
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ],
        )
        .await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_simple_binary_name_0(thread, parameters).await?;
    let result_object = result.expect("string").as_string()?;
    assert_eq!(result_object.as_str(), "Node");
    Ok(())
}

#[tokio::test]
async fn test_get_simple_binary_name_0_non_inner_class_returns_none() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_simple_binary_name_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_get_superclass() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_superclass(thread, parameters).await?.expect("result");
    let result_object = result.as_object_ref()?;
    let class_name = result_object.value("name")?.as_string()?;
    assert_eq!(class_name, "java.lang.Object");
    Ok(())
}

#[tokio::test]
async fn test_get_superclass_primitive() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_superclass(thread, parameters).await?;
    assert_eq!(Some(Value::Object(None)), result);
    Ok(())
}

#[tokio::test]
async fn test_get_superclass_void() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("void").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_superclass(thread, parameters).await?;
    assert_eq!(Some(Value::Object(None)), result);
    Ok(())
}

#[tokio::test]
async fn test_get_superclass_interface() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.io.Serializable").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = get_superclass(thread, parameters).await?;
    assert_eq!(Some(Value::Object(None)), result);
    Ok(())
}

#[tokio::test]
async fn test_init_class_name() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = init_class_name(thread, parameters).await?.expect("result");
    let result_object = result.as_string()?;
    assert_eq!(result_object, "java.lang.String");
    Ok(())
}

#[tokio::test]
async fn test_is_array() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("[I").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_array(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_is_array_false() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("int").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_array(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_assignable_from() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object("java.lang.Object", "", &[] as &[Value])
        .await?;
    let string_object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object, string_object]);
    let result = is_assignable_from(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_is_assignable_from_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object("java.lang.Object", "", &[] as &[Value])
        .await?;
    let string_object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![string_object, object]);
    let result = is_assignable_from(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_assignable_from_npe() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object("java.lang.Object", "", &[] as &[Value])
        .await?;
    let null_object = Value::Object(None);
    let parameters = Parameters::new(vec![object, null_object]);
    let result = is_assignable_from(thread, parameters).await;
    assert!(matches!(
        result,
        Err(JavaError(NullPointerException(Some(_))))
    ));
    Ok(())
}

#[tokio::test]
async fn test_is_hidden() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Object").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_hidden(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_instance() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object("java.lang.Object", "", &[] as &[Value])
        .await?;
    let string_object = "foo".to_object(&thread).await?;
    let parameters = Parameters::new(vec![object, string_object]);
    let result = is_instance(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_is_instance_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread
        .object("java.lang.Object", "", &[] as &[Value])
        .await?;
    let null_object = Value::Object(None);
    let parameters = Parameters::new(vec![object, null_object]);
    let result = is_instance(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_interface() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("java.lang.Cloneable").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_interface(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_is_interface_false() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_interface(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_primitive() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("int").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_primitive(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_is_primitive_false() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_primitive(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_record_0_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_record_0(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_record_0_rejects_malformed_record_classes() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let record_superclass = thread.class("java/lang/Record").await?;
    let object_superclass = thread.class("java/lang/Object").await?;
    let vm = thread.vm()?;
    let class_loader_lock = vm.class_loader();
    let class_loader = class_loader_lock.read().await;

    // 1. Non-final class extending java/lang/Record with Record attribute
    let non_final_cf = create_mock_record_class_file(
        "NonFinalRecord",
        "java/lang/Record",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        true,
    )?;
    let non_final = Class::from(Some(Arc::downgrade(&class_loader)), non_final_cf)?;
    non_final.set_parent(Some(record_superclass.clone()))?;
    class_loader.register(non_final.clone()).await?;

    // 2. Final class extending java/lang/Object with Record attribute
    let wrong_super_cf = create_mock_record_class_file(
        "WrongSuperRecord",
        "java/lang/Object",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
        true,
    )?;
    let wrong_super = Class::from(Some(Arc::downgrade(&class_loader)), wrong_super_cf)?;
    wrong_super.set_parent(Some(object_superclass))?;
    class_loader.register(wrong_super.clone()).await?;

    // 3. Final class extending java/lang/Record WITHOUT Record attribute
    let no_attr_cf = create_mock_record_class_file(
        "NoAttrRecord",
        "java/lang/Record",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
        false,
    )?;
    let no_attr = Class::from(Some(Arc::downgrade(&class_loader)), no_attr_cf)?;
    no_attr.set_parent(Some(record_superclass))?;
    class_loader.register(no_attr.clone()).await?;
    drop(class_loader);

    for invalid_class in [non_final, wrong_super, no_attr] {
        let class_object = invalid_class.to_object(&thread).await?;
        let is_rec =
            is_record_0(thread.clone(), Parameters::new(vec![class_object.clone()])).await?;
        assert_eq!(is_rec, Some(Value::from(false)));
        let components =
            get_record_components_0(thread.clone(), Parameters::new(vec![class_object])).await?;
        assert_eq!(components, Some(Value::Object(None)));
    }

    Ok(())
}

#[tokio::test]
async fn test_is_hidden_false() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("java.lang.String").await?;
    let object = class.to_object(&thread).await?;
    let parameters = Parameters::new(vec![object]);
    let result = is_hidden(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_is_hidden_true() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    // Load a class file and create a hidden class from it (ArrayList has no sealed supertypes)
    let class = thread.class("java.util.ArrayList").await?;
    let class_file = class.class_file().clone();

    // Create a hidden class
    let vm = thread.vm()?;
    let suffix = vm.next_hidden_class_suffix()?;
    let hidden_class = Class::from_hidden(None, class_file, suffix)?;

    // Register the hidden class so it can be found
    thread.register_class(hidden_class.clone()).await?;

    // Get the class object for the hidden class
    let object = hidden_class.to_object(&thread).await?;

    let parameters = Parameters::new(vec![object]);
    let result = is_hidden(thread, parameters).await?;
    assert_eq!(result, Some(Value::from(true)));
    Ok(())
}

#[tokio::test]
async fn test_register_natives() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = register_natives(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_set_signers() -> Result<()> {
    let (vm, thread) = crate::test::java21_thread().await?;
    let class = thread.class("java.lang.Integer").await?;
    let class_object = class.to_object(&thread).await?;
    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let signer = "test-signer".to_object(&thread).await?;
    let signers = Value::new_object(
        vm.garbage_collector(),
        Reference::try_from((object_array_class, vec![signer]))?,
    );
    let result = set_signers(
        thread.clone(),
        Parameters::new(vec![class_object.clone(), signers.clone()]),
    )
    .await?;
    assert_eq!(result, None);

    let retrieved = get_signers(thread.clone(), Parameters::new(vec![class_object.clone()]))
        .await?
        .expect("signers");
    assert_eq!(retrieved, signers);

    // Clearing signers with null resets getSigners to null.
    set_signers(
        thread.clone(),
        Parameters::new(vec![class_object.clone(), Value::Object(None)]),
    )
    .await?;
    let cleared = get_signers(thread, Parameters::new(vec![class_object])).await?;
    assert_eq!(cleared, Some(Value::Object(None)));
    Ok(())
}

#[tokio::test]
async fn test_platform_class_loader_detection_and_fallback() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let platform_class = thread
        .class("jdk/internal/loader/ClassLoaders$PlatformClassLoader")
        .await?;
    let string_class = thread.class("java/lang/String").await?;
    assert!(loading::is_platform_or_ext_class_loader(&platform_class)?);
    assert!(!loading::is_platform_or_ext_class_loader(&string_class)?);

    // Subclass of PlatformClassLoader is also detected via parent chain walk.
    let mut cp = ConstantPool::new();
    let this_idx = cp.add_class("CustomPlatformClassLoader")?;
    let super_idx = cp.add_class("jdk/internal/loader/ClassLoaders$PlatformClassLoader")?;
    let class_file = ClassFile {
        version: JAVA_17,
        constant_pool: cp,
        this_class: this_idx,
        super_class: super_idx,
        ..Default::default()
    };
    let vm = thread.vm()?;
    let loader = vm.class_loader().read().await.clone();
    let sub_class = Class::from(Some(Arc::downgrade(&loader)), class_file)?;
    sub_class.set_parent(Some(platform_class))?;
    assert!(loading::is_platform_or_ext_class_loader(&sub_class)?);

    // PlatformClassLoader must not fall back to application classpath classes like `Simple`.
    let platform_loader = thread
        .try_invoke(
            "java.lang.ClassLoader",
            "getPlatformClassLoader()Ljava/lang/ClassLoader;",
            &[] as &[Value],
        )
        .await?;
    let mut params = Parameters::default();
    params.push("Simple".to_object(&thread).await?);
    params.push_bool(false);
    params.push(platform_loader);
    params.push(Value::Object(None));
    assert!(for_name_0(thread, params).await.is_err());
    Ok(())
}

async fn make_nest_class<T: Thread + 'static>(
    thread: &Arc<T>,
    name: &str,
    member_names: &[&str],
    extra_raw_indexes: &[u16],
) -> Result<Arc<Class>> {
    use ristretto_classfile::JAVA_11;

    let mut cp = ConstantPool::new();
    let this_idx = cp.add_class(name)?;
    let super_idx = cp.add_class("java/lang/Object")?;
    let mut attributes = Vec::new();
    if !member_names.is_empty() || !extra_raw_indexes.is_empty() {
        let attr_name = cp.add_utf8("NestMembers")?;
        let mut class_indexes = Vec::new();
        for &member in member_names {
            class_indexes.push(cp.add_class(member)?);
        }
        class_indexes.extend_from_slice(extra_raw_indexes);
        attributes.push(Attribute::NestMembers {
            name_index: attr_name,
            class_indexes,
        });
    }
    let class_file = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        this_class: this_idx,
        super_class: super_idx,
        attributes,
        ..Default::default()
    };
    let vm = thread.vm()?;
    let loader = vm.class_loader().read().await.clone();
    let class = Class::from(Some(Arc::downgrade(&loader)), class_file)?;
    let object_class = thread.class("java/lang/Object").await?;
    class.set_parent(Some(object_class))?;
    thread.register_class(class.clone()).await?;
    Ok(class)
}

#[tokio::test]
async fn test_get_nest_members_0_invalid_entries_java11_and_java25() -> Result<()> {
    use ristretto_types::JavaError::IncompatibleClassChangeError;

    // Java 25 (ignore_invalid = true): skips bad CP index, array name, unresolvable class,
    // cross-package class, duplicate host, and same-package class without matching NestHost.
    let (_vm25, thread25) = crate::test::thread().await?;
    let _non_member25 = make_nest_class(&thread25, "nesttest/NonMember", &[], &[]).await?;
    let host25 = make_nest_class(
        &thread25,
        "nesttest/HostSkip",
        &[
            "[Ljava/lang/String;",
            "nesttest/MissingMember",
            "java/lang/Object",
            "nesttest/HostSkip",
            "nesttest/NonMember",
        ],
        &[u16::MAX],
    )
    .await?;
    let host25_obj = host25.to_object(&thread25).await?;
    let result25 = get_nest_members_0(thread25, Parameters::new(vec![host25_obj]))
        .await?
        .expect("members array");
    let (_arr_class, elements25) = result25.as_class_vec_ref()?;
    assert_eq!(elements25.len(), 1);

    // Java 11 (ignore_invalid = false): every invalid NestMembers entry fails strictly.
    let (_vm11, thread11) = crate::test::java11_thread().await?;
    let _non_member11 = make_nest_class(&thread11, "nesttest/NonMember", &[], &[]).await?;

    let bad_cp_host = make_nest_class(&thread11, "nesttest/HostBadCp", &[], &[u16::MAX]).await?;
    let bad_cp_obj = bad_cp_host.to_object(&thread11).await?;
    assert!(
        get_nest_members_0(thread11.clone(), Parameters::new(vec![bad_cp_obj]))
            .await
            .is_err()
    );

    let array_host = make_nest_class(
        &thread11,
        "nesttest/HostArray",
        &["[Ljava/lang/String;"],
        &[],
    )
    .await?;
    let array_obj = array_host.to_object(&thread11).await?;
    assert!(matches!(
        get_nest_members_0(thread11.clone(), Parameters::new(vec![array_obj])).await,
        Err(JavaError(IncompatibleClassChangeError(_)))
    ));

    let missing_host = make_nest_class(
        &thread11,
        "nesttest/HostMissing",
        &["nesttest/DoesNotExist"],
        &[],
    )
    .await?;
    let missing_obj = missing_host.to_object(&thread11).await?;
    assert!(
        get_nest_members_0(thread11.clone(), Parameters::new(vec![missing_obj]))
            .await
            .is_err()
    );

    let cross_pkg_host = make_nest_class(
        &thread11,
        "nesttest/HostCrossPkg",
        &["java/lang/Object"],
        &[],
    )
    .await?;
    let cross_pkg_obj = cross_pkg_host.to_object(&thread11).await?;
    assert!(matches!(
        get_nest_members_0(thread11.clone(), Parameters::new(vec![cross_pkg_obj])).await,
        Err(JavaError(IncompatibleClassChangeError(_)))
    ));

    let mismatch_host = make_nest_class(
        &thread11,
        "nesttest/HostMismatch",
        &["nesttest/NonMember"],
        &[],
    )
    .await?;
    let mismatch_obj = mismatch_host.to_object(&thread11).await?;
    assert!(matches!(
        get_nest_members_0(thread11, Parameters::new(vec![mismatch_obj])).await,
        Err(JavaError(IncompatibleClassChangeError(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn test_get_class_fallbacks_and_resolve_referenced_class() -> Result<()> {
    let (vm, thread) = crate::test::java25_thread().await?;
    let gc = vm.garbage_collector();

    // Non-Class object passed to get_class & get_class_no_init returns its own runtime class
    let s = "hello".to_object(&thread).await?;
    assert_eq!(get_class(&*thread, &s).await?.name(), "java/lang/String");
    assert_eq!(
        get_class_no_init(&*thread, &s).await?.name(),
        "java/lang/String"
    );

    // Unregistered synthetic java/lang/Class mirror falls back to name lookup
    let cls_cls = thread.class("java/lang/Class").await?;
    let mut raw_mirror = ristretto_classloader::Object::new(cls_cls)?;
    raw_mirror.set_value("name", "java.lang.Integer".to_object(&thread).await?)?;
    let mirror_val = Value::from_object(gc, raw_mirror);
    assert_eq!(
        get_class(&*thread, &mirror_val).await?.name(),
        "java/lang/Integer"
    );
    assert_eq!(
        get_class_no_init(&*thread, &mirror_val).await?.name(),
        "java/lang/Integer"
    );

    // resolve_referenced_class missing -> NoClassDefFoundError
    let str_cls = thread.class("java/lang/String").await?;
    let missing = JavaStr::cow_from_str("com/missing/NoSuchRef");
    assert!(matches!(
        resolve_referenced_class(&thread, &str_cls, &missing).await,
        Err(JavaError(NoClassDefFoundError(_)))
    ));
    Ok(())
}

fn build_throwing_loader_class(
    boot: &Arc<ristretto_classloader::ClassLoader>,
    cl_base: &Arc<Class>,
    loader_name: &str,
    exc_cls_name: &str,
) -> Result<Arc<Class>> {
    let mut cp = ConstantPool::default();
    let this_c = cp.add_class(loader_name)?;
    let sup_c = cp.add_class("java/lang/ClassLoader")?;
    let exc_c = cp.add_class(exc_cls_name)?;
    let exc_init = cp.add_method_ref(exc_c, CONSTRUCTOR_NAME, "()V")?;
    let code_name = cp.add_utf8("Code")?;
    let load_name = cp.add_utf8("loadClass")?;
    let load_desc = cp.add_utf8("(Ljava/lang/String;)Ljava/lang/Class;")?;
    let l_cls = Class::from(
        Some(Arc::downgrade(boot)),
        ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_c,
            super_class: sup_c,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: load_name,
                descriptor_index: load_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 2,
                    code: vec![
                        Instruction::New(exc_c),
                        Instruction::Dup,
                        Instruction::Invokespecial(exc_init),
                        Instruction::Athrow,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    l_cls.set_parent(Some(cl_base.clone()))?;
    Ok(l_cls)
}

#[tokio::test]
async fn test_resolve_referenced_class_custom_loader_throwables() -> Result<()> {
    let (vm, thread) = crate::test::java25_thread().await?;
    let gc = vm.garbage_collector();
    let missing = JavaStr::cow_from_str("com/missing/NoSuchRef");
    let boot = vm.class_loader().read().await.clone();
    let cl_base = thread.class("java/lang/ClassLoader").await?;
    for (loader_name, exc_cls_name, expect_ncdfe) in [
        (
            "com/test/CnfeLoader",
            "java/lang/ClassNotFoundException",
            true,
        ),
        ("com/test/ReLoader", "java/lang/RuntimeException", false),
    ] {
        let l_cls = build_throwing_loader_class(&boot, &cl_base, loader_name, exc_cls_name)?;
        let l_obj = Value::from_object(gc, ristretto_classloader::Object::new(l_cls)?);
        let custom_cl = ristretto_classloader::ClassLoader::new(
            loader_name,
            ristretto_classloader::ClassPath::from(&[] as &[&str]),
        );
        custom_cl.set_object(Some(l_obj)).await;
        let mut ccp = ConstantPool::default();
        let c_this = ccp.add_class("com/test/CallerDummy")?;
        let c_sup = ccp.add_class("java/lang/Object")?;
        let caller = Class::from(
            Some(Arc::downgrade(&custom_cl)),
            ClassFile {
                version: JAVA_17,
                constant_pool: ccp,
                this_class: c_this,
                super_class: c_sup,
                ..Default::default()
            },
        )?;
        let res = resolve_referenced_class(&thread, &caller, &missing).await;
        if let Err(ristretto_types::Error::Throwable(t)) = res {
            let expected_cls = if expect_ncdfe {
                "java/lang/NoClassDefFoundError"
            } else {
                "java/lang/RuntimeException"
            };
            assert_eq!(t.as_object_ref()?.class().name(), expected_cls);
        } else {
            assert!(res.is_err());
        }
    }
    Ok(())
}
