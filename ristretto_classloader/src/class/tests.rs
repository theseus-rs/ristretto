use super::*;
use crate::Error::{FieldNotFound, IllegalAccessError, MethodNotFound};
use crate::{ClassPath, Error, Value, runtime};
use ristretto_classfile::{BaseType, CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME};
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

    let static_field_index = constant_pool.add_field_ref(class_name_index, "staticField", "I")?;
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
fn test_is_verified_ok_distinguishes_failure_from_success() -> Result<()> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("VerifyStateClass")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: ristretto_classfile::JAVA_21,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        ..Default::default()
    };

    let failed = Class::from(None, cf.clone())?;
    assert!(!failed.is_verified());
    assert!(!failed.is_verified_ok());
    let _ = failed.verify_cached_with(|| {
        Err(VerificationFailure::new(
            ErrorClass::VerifyError,
            "bad bytecode",
        ))
    });
    assert!(failed.is_verified());
    assert!(!failed.is_verified_ok());

    let succeeded = Class::from(None, cf)?;
    assert!(!succeeded.is_verified());
    assert!(!succeeded.is_verified_ok());
    let _ = succeeded.verify_cached_with(|| Ok(()));
    assert!(succeeded.is_verified());
    assert!(succeeded.is_verified_ok());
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
async fn redefinition_keeps_old_method_metadata_and_the_retransformation_base() -> Result<()> {
    let mut original = object_class().await?.class_file().clone();
    original.code_source_url = Some("file:/fixture/".into());
    let class = Class::from(None, original)?;
    let old_method = class.try_get_method("toString", "()Ljava/lang/String;")?;
    let first_file = class.current_class_file();
    assert_eq!(class.current_source_file().as_deref(), Some("Object.java"));

    let mut replacement = first_file.as_ref().clone();
    replacement.code_source_url = None;
    let new_source = replacement.constant_pool.add_utf8("Replacement.java")?;
    for attribute in &mut replacement.attributes {
        if let Attribute::SourceFile {
            source_file_index, ..
        } = attribute
        {
            *source_file_index = new_source;
        }
    }
    let mut bytes = Vec::new();
    replacement.to_bytes(&mut bytes)?;
    let base: Arc<[u8]> = bytes.into();
    assert_eq!(class.validate_redefinition(&replacement), Ok(()));
    assert_eq!(
        class.apply_redefinition(replacement, Some(base.clone()))?,
        1
    );
    let new_method = class.try_get_method("toString", "()Ljava/lang/String;")?;
    assert!(!Arc::ptr_eq(&old_method, &new_method));
    assert!(Arc::ptr_eq(
        old_method.class_file().expect("old method owner"),
        &first_file
    ));
    assert!(Arc::ptr_eq(
        new_method.class_file().expect("new method owner"),
        &class.current_class_file()
    ));
    assert_eq!(
        class.current_source_file().as_deref(),
        Some("Replacement.java")
    );
    assert_eq!(
        class.current_class_file().code_source_url.as_deref(),
        Some("file:/fixture/")
    );

    assert_eq!(
        class.apply_redefinition(first_file.as_ref().clone(), None)?,
        2
    );
    assert_eq!(class.current_source_file().as_deref(), Some("Object.java"));
    assert!(Arc::ptr_eq(
        &class.retransform_base_bytes().expect("base bytes retained"),
        &base
    ));
    Ok(())
}

#[tokio::test]
async fn redefinition_validates_nest_sealed_and_record_attributes() -> Result<()> {
    let mut base = object_class().await?.class_file().clone();
    let nest_host_name = base.constant_pool.add_utf8("NestHost")?;
    let host_a = base.constant_pool.add_class("pkg/HostA")?;
    let host_b = base.constant_pool.add_class("pkg/HostB")?;
    let nest_members_name = base.constant_pool.add_utf8("NestMembers")?;
    let member_a = base.constant_pool.add_class("pkg/MemberA")?;
    let member_b = base.constant_pool.add_class("pkg/MemberB")?;
    let permitted_name = base.constant_pool.add_utf8("PermittedSubclasses")?;
    let sub_a = base.constant_pool.add_class("pkg/SubA")?;
    let sub_b = base.constant_pool.add_class("pkg/SubB")?;
    let record_name = base.constant_pool.add_utf8("Record")?;
    let comp_x = base.constant_pool.add_utf8("x")?;
    let comp_y = base.constant_pool.add_utf8("y")?;
    let comp_desc = base.constant_pool.add_utf8("I")?;

    base.attributes.push(Attribute::NestHost {
        name_index: nest_host_name,
        host_class_index: host_a,
    });
    base.attributes.push(Attribute::NestMembers {
        name_index: nest_members_name,
        class_indexes: vec![member_a],
    });
    base.attributes.push(Attribute::PermittedSubclasses {
        name_index: permitted_name,
        class_indexes: vec![sub_a],
    });
    base.attributes.push(Attribute::Record {
        name_index: record_name,
        records: vec![ristretto_classfile::attributes::Record {
            name_index: comp_x,
            descriptor_index: comp_desc,
            attributes: Vec::new(),
        }],
    });

    let class = Class::from(None, base.clone())?;
    assert_eq!(class.validate_redefinition(&base), Ok(()));

    let mut changed_host = base.clone();
    for attr in &mut changed_host.attributes {
        if let Attribute::NestHost {
            host_class_index, ..
        } = attr
        {
            *host_class_index = host_b;
        }
    }
    let err = class.validate_redefinition(&changed_host).unwrap_err();
    assert!(err.contains("NestHost attribute changed"), "got: {err}");

    let mut changed_members = base.clone();
    for attr in &mut changed_members.attributes {
        if let Attribute::NestMembers { class_indexes, .. } = attr {
            *class_indexes = vec![member_b];
        }
    }
    let err = class.validate_redefinition(&changed_members).unwrap_err();
    assert!(err.contains("NestMembers attribute changed"), "got: {err}");

    let mut changed_permitted = base.clone();
    for attr in &mut changed_permitted.attributes {
        if let Attribute::PermittedSubclasses { class_indexes, .. } = attr {
            *class_indexes = vec![sub_b];
        }
    }
    let err = class.validate_redefinition(&changed_permitted).unwrap_err();
    assert!(
        err.contains("PermittedSubclasses attribute changed"),
        "got: {err}"
    );

    let mut changed_record = base;
    for attr in &mut changed_record.attributes {
        if let Attribute::Record { records, .. } = attr
            && let Some(record) = records.first_mut()
        {
            record.name_index = comp_y;
        }
    }
    let err = class.validate_redefinition(&changed_record).unwrap_err();
    assert!(err.contains("Record attribute changed"), "got: {err}");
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

#[test]
fn test_declared_static_value_does_not_inherit_from_parent() -> Result<()> {
    let mut parent_pool = ConstantPool::new();
    let parent_this = parent_pool.add_class("ParentEvent")?;
    let field_name = parent_pool.add_utf8("eventConfiguration")?;
    let field_desc = parent_pool.add_utf8("Ljava/lang/Object;")?;
    let parent = Class::from(
        None,
        ClassFile {
            constant_pool: parent_pool,
            this_class: parent_this,
            fields: vec![ristretto_classfile::Field {
                access_flags: FieldAccessFlags::PRIVATE
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::SYNTHETIC,
                name_index: field_name,
                descriptor_index: field_desc,
                field_type: FieldType::parse("Ljava/lang/Object;")?,
                attributes: Vec::new(),
            }],
            ..Default::default()
        },
    )?;

    let mut child_pool = ConstantPool::new();
    let child_this = child_pool.add_class("ChildWithoutConfig")?;
    let child_super = child_pool.add_class("ParentEvent")?;
    let child = Class::from(
        None,
        ClassFile {
            constant_pool: child_pool,
            this_class: child_this,
            super_class: child_super,
            ..Default::default()
        },
    )?;
    child.set_parent(Some(parent.clone()))?;

    assert_eq!(
        parent.declared_static_value("eventConfiguration")?,
        Value::Object(None)
    );
    parent.set_declared_static_value("eventConfiguration", Value::Object(None))?;
    assert!(parent.declared_static_value("missingField").is_err());
    assert!(
        parent
            .set_declared_static_value("missingField", Value::Object(None))
            .is_err()
    );
    assert!(child.declared_static_value("eventConfiguration").is_err());
    assert!(
        child
            .set_declared_static_value("eventConfiguration", Value::Object(None))
            .is_err()
    );
    // Regular static_value still resolves inherited fields, while declared_static_value does not.
    assert_eq!(
        child.static_value("eventConfiguration")?,
        Value::Object(None)
    );

    // Also cover volatile static field ordering in declared_static_value / set_declared_static_value.
    let mut vol_pool = ConstantPool::new();
    let vol_this = vol_pool.add_class("VolatileStaticHost")?;
    let vol_name = vol_pool.add_utf8("flag")?;
    let vol_desc = vol_pool.add_utf8("I")?;
    let vol_cls = Class::from(
        None,
        ClassFile {
            constant_pool: vol_pool,
            this_class: vol_this,
            fields: vec![ristretto_classfile::Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::VOLATILE,
                name_index: vol_name,
                descriptor_index: vol_desc,
                field_type: FieldType::parse("I")?,
                attributes: Vec::new(),
            }],
            ..Default::default()
        },
    )?;
    vol_cls.set_declared_static_value("flag", Value::Int(7))?;
    assert_eq!(vol_cls.declared_static_value("flag")?, Value::Int(7));
    Ok(())
}
