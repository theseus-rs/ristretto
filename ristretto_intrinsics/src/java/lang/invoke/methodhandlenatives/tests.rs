use super::resolution::{get_reference_kind, resolution_failure};
use super::*;
use crate::jdk::internal::misc::r#unsafe::STATIC_FIELD_OFFSET_MASK;
use ristretto_classfile::{FieldAccessFlags, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::{Object, Reference, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[tokio::test]
async fn test_clear_call_site_context() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
    let mut parameters = Parameters::default();
    parameters.push(Value::Object(None));
    let result = clear_call_site_context(thread, parameters)?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_copy_out_bootstrap_arguments() -> Result<()> {
    let (vm, thread) = crate::test::thread().await.expect("thread");
    let collector = vm.garbage_collector();
    let mut parameters = Parameters::default();

    let string_class = thread.class("java.lang.String").await?;
    let caller = string_class.to_object(&thread).await?;

    let index_info = Value::new_object(collector, Reference::from(vec![0i32]));

    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let reference = Reference::try_from((object_array_class, vec![Value::Object(None)]))?;
    let buffer = Value::new_object(collector, reference);

    // Function pops: if_not_available, resolve, pos, buf, end, start, index_info, caller
    // So we push in reverse: caller, index_info, start, end, buf, pos, resolve, if_not_available
    parameters.push(caller); // caller
    parameters.push(index_info); // indexInfo
    parameters.push(Value::Int(0)); // start
    parameters.push(Value::Int(0)); // end (0 means no elements to copy)
    parameters.push(buffer); // buffer
    parameters.push(Value::Int(0)); // pos
    parameters.push(Value::Int(0)); // resolve = false
    parameters.push(Value::Object(None)); // ifNotAvailable

    let result = copy_out_bootstrap_arguments(thread, parameters).await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_expand() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;

    // Use to_object to create a proper java.lang.Class object with the "name" field set
    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;

    // Use MAX_VALUE as a real existing field
    let name = "MAX_VALUE".to_object(&thread).await?;
    member_name.set_value("name", name)?;

    let type_object = Value::Object(None);
    member_name.set_value("type", type_object)?;

    let flags = MemberNameFlags::IS_FIELD.bits()
        | i32::from(FieldAccessFlags::PUBLIC.bits())
        | i32::from(FieldAccessFlags::STATIC.bits())
        | i32::from(FieldAccessFlags::FINAL.bits())
        | (i32::from(ReferenceKind::GetStatic.kind()) << 24);
    member_name.set_value("flags", Value::Int(flags))?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    let result = expand(thread, parameters).await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_get_constant() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
    let mut parameters = Parameters::default();
    // GC_COUNT_MAX constant index
    parameters.push(Value::Int(0));
    let result = get_constant(thread, parameters)?;
    // GC_COUNT_MAX = 0 (no limit)
    assert_eq!(Some(Value::Int(0)), result);
    Ok(())
}

#[tokio::test]
async fn test_get_member_vm_info() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;

    let vmindex = "test_signature".to_object(&thread).await?;
    member_name.set_value("vmindex", vmindex)?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));

    let result = get_member_vm_info(thread, parameters).await?;

    if let Some(Value::Object(Some(reference))) = result {
        let array_value = Value::Object(Some(reference));
        let array: Vec<Value> = array_value.try_into().expect("array");
        assert_eq!(2, array.len());
        assert!(matches!(array.first(), Some(Value::Object(Some(_)))));
    } else {
        panic!("Expected Object array result");
    }
    Ok(())
}

#[tokio::test]
async fn test_get_members() -> Result<()> {
    let (vm, thread) = crate::test::java17_thread().await.expect("thread");
    let collector = vm.garbage_collector();
    let mut parameters = Parameters::default();

    let defc_class = thread.class("java.lang.Integer").await?;
    let defc = defc_class.to_object(&thread).await?;

    let match_name = Value::Object(None);
    let match_sig = Value::Object(None);
    let match_flags = Value::Int(MemberNameFlags::IS_FIELD.bits());
    let caller = Value::Object(None);
    let skip = Value::Int(0);

    let member_name_array_class = thread.class("[Ljava/lang/invoke/MemberName;").await?;
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut elements = Vec::new();
    for _ in 0..10 {
        elements.push(Value::new_object(
            collector,
            Reference::Object(Object::new(member_name_class.clone())?),
        ));
    }
    let results = {
        let reference = Reference::try_from((member_name_array_class, elements))?;
        Value::new_object(collector, reference)
    };

    parameters.push(defc);
    parameters.push(match_name);
    parameters.push(match_sig);
    parameters.push(match_flags);
    parameters.push(caller);
    parameters.push(skip);
    parameters.push(results);

    let result = get_members(thread, parameters).await?;

    if let Some(Value::Int(count)) = result {
        assert!(count > 0);
    } else {
        panic!("Expected int result");
    }
    Ok(())
}

#[tokio::test]
async fn legacy_member_factory_returns_all_declared_string_members() -> Result<()> {
    use ristretto_classloader::{JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION};

    const FACTORY: &str = "java/lang/invoke/MemberName$Factory";
    for version in [JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION] {
        let (vm, thread) = crate::test::version_thread(version).await?;
        let factory = vm.class(FACTORY).await?.static_value("INSTANCE")?;
        let string = vm
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        for (kind, reflection_type) in [
            ("Methods", "Method"),
            ("Fields", "Field"),
            ("Constructors", "Constructor"),
        ] {
            let mut arguments = vec![factory.clone(), string.clone()];
            let options = if kind == "Constructors" {
                ""
            } else {
                arguments.push(Value::from(false));
                "Z"
            };
            arguments.push(string.clone());
            let query =
                format!("get{kind}(Ljava/lang/Class;{options}Ljava/lang/Class;)Ljava/util/List;");
            let members = vm.try_invoke(FACTORY, query, &arguments).await?;
            let size = vm
                .try_invoke("java/util/ArrayList", "size()I", &[members])
                .await?
                .as_i32()?;
            let reflection = format!("getDeclared{kind}()[Ljava/lang/reflect/{reflection_type};");
            let declared: Vec<Value> = vm
                .try_invoke("java/lang/Class", reflection, std::slice::from_ref(&string))
                .await?
                .try_into()?;
            assert_eq!(
                declared.len(),
                usize::try_from(size)?,
                "Java {version} {kind}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn test_get_named_con() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();

    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let reference = Reference::try_from((object_array_class, vec![Value::Object(None)]))?;
    let box_array = Value::new_object(thread.vm()?.garbage_collector(), reference);

    // which = 0 (GC_COUNT_MAX)
    parameters.push(Value::Int(0));
    parameters.push(box_array);

    let result = get_named_con(thread, parameters).await?;
    // Index 0 is GC_COUNT_MAX with value 0
    assert_eq!(Some(Value::Int(0)), result);
    Ok(())
}

#[tokio::test]
async fn test_get_named_con_unknown() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();

    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let reference = Reference::try_from((object_array_class, vec![Value::Object(None)]))?;
    let box_array = Value::new_object(thread.vm()?.garbage_collector(), reference);

    // unknown index
    parameters.push(Value::Int(999));
    parameters.push(box_array);

    let result = get_named_con(thread, parameters).await?;
    // Unknown index returns -1
    assert_eq!(Some(Value::Int(-1)), result);
    Ok(())
}

#[tokio::test]
async fn test_init() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();

    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let member_name = Object::new(member_name_class)?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    parameters.push(Value::Object(None));

    let result = init(thread, parameters).await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_init_with_field() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let collector = vm.garbage_collector();
    let mut parameters = Parameters::default();

    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let member_name = Object::new(member_name_class)?;

    let field_class = thread.class("java.lang.reflect.Field").await?;
    let mut field_object = Object::new(field_class)?;

    let declaring_class = thread.class("java.lang.Integer").await?;
    let declaring_class_object = declaring_class.to_object(&thread).await?;
    field_object.set_value("clazz", declaring_class_object)?;

    let field_name = "MAX_VALUE".to_object(&thread).await?;
    field_object.set_value("name", field_name)?;

    let int_class = thread.class("int").await?;
    let int_class_object = int_class.to_object(&thread).await?;
    field_object.set_value("type", int_class_object)?;

    // PUBLIC | STATIC | FINAL
    let modifiers = FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL;
    field_object.set_value("modifiers", Value::Int(i32::from(modifiers.bits())))?;

    parameters.push(Value::new_object(collector, Reference::Object(member_name)));
    parameters.push(Value::new_object(
        collector,
        Reference::Object(field_object),
    ));

    let result = init(thread, parameters).await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_init_with_method_reference_kinds() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let collector = vm.garbage_collector();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let method_class = thread.class("java.lang.reflect.Method").await?;
    let int_class = thread.class("int").await?.to_object(&thread).await?;
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let empty_params = Value::new_object(
        collector,
        Reference::try_from((class_array_class, Vec::<Value>::new()))?,
    );

    let cases = [
        (
            "java.lang.Integer",
            "staticMethod",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            ReferenceKind::InvokeStatic,
        ),
        (
            "java.lang.String",
            "virtualMethod",
            MethodAccessFlags::PUBLIC,
            ReferenceKind::InvokeVirtual,
        ),
        (
            "java.lang.String",
            "privateMethod",
            MethodAccessFlags::PRIVATE,
            ReferenceKind::InvokeSpecial,
        ),
        (
            "java.lang.CharSequence",
            "ifaceVirtual",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            ReferenceKind::InvokeInterface,
        ),
        (
            "java.lang.CharSequence",
            "ifaceStatic",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            ReferenceKind::InvokeStatic,
        ),
        (
            "java.lang.CharSequence",
            "ifacePrivate",
            MethodAccessFlags::PRIVATE,
            ReferenceKind::InvokeSpecial,
        ),
    ];

    for (owner_name, method_name, modifiers, expected_kind) in cases {
        let member_name = Value::new_object(
            collector,
            Reference::Object(Object::new(member_name_class.clone())?),
        );
        let mut method_object = Object::new(method_class.clone())?;
        let declaring_class = thread.class(owner_name).await?.to_object(&thread).await?;
        method_object.set_value("clazz", declaring_class)?;
        method_object.set_value("name", method_name.to_object(&thread).await?)?;
        method_object.set_value("returnType", int_class.clone())?;
        method_object.set_value("parameterTypes", empty_params.clone())?;
        method_object.set_value("modifiers", Value::Int(i32::from(modifiers.bits())))?;
        let method_val = Value::new_object(collector, Reference::Object(method_object));

        let mut parameters = Parameters::default();
        parameters.push(member_name.clone());
        parameters.push(method_val);
        assert_eq!(init(thread.clone(), parameters).await?, None);

        let flags = member_name.as_object_ref()?.value("flags")?.as_i32()?;
        let actual_kind = get_reference_kind(flags)?;
        assert_eq!(
            actual_kind, expected_kind,
            "unexpected refKind for {owner_name}.{method_name}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn test_object_field_offset() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;
    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;
    let value_string = "value".to_object(&thread).await?;
    member_name.set_value("name", value_string)?;
    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    let result = object_field_offset(thread, parameters).await?;
    assert_eq!(
        Some(Value::Long(i64::try_from(ristretto_gc::HEADER_SIZE)?)),
        result
    );
    Ok(())
}

#[tokio::test]
async fn test_register_natives() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = register_natives(thread, Parameters::default())?;
    assert_eq!(None, result);
    Ok(())
}

#[test]
fn test_get_reference_kind() -> Result<()> {
    let reference_kind =
        MemberNameFlags::IS_METHOD.bits() | (i32::from(ReferenceKind::InvokeStatic.kind()) << 24);

    assert_eq!(
        get_reference_kind(reference_kind)?,
        ReferenceKind::InvokeStatic
    );
    Ok(())
}

#[tokio::test]
async fn test_set_call_site_target_normal() -> Result<()> {
    let (vm, thread) = crate::test::thread().await.expect("thread");
    let collector = vm.garbage_collector();
    let mut parameters = Parameters::default();
    let method_handle_class = thread.class("java.lang.invoke.MethodHandle").await?;
    let method_handle = Value::new_object(
        collector,
        Reference::Object(Object::new(method_handle_class)?),
    );
    let call_site_class = thread.class("java.lang.invoke.CallSite").await?;
    let call_site = Value::new_object(collector, Reference::Object(Object::new(call_site_class)?));
    parameters.push(call_site.clone());
    parameters.push(method_handle.clone());
    let result = set_call_site_target_normal(thread, parameters)?;
    assert_eq!(None, result);
    assert_eq!(method_handle, call_site.as_object_ref()?.value("target")?);
    Ok(())
}

#[tokio::test]
async fn test_set_call_site_target_volatile() -> Result<()> {
    let (vm, thread) = crate::test::thread().await.expect("thread");
    let collector = vm.garbage_collector();
    let mut parameters = Parameters::default();
    let method_handle_class = thread.class("java.lang.invoke.MethodHandle").await?;
    let method_handle = Value::new_object(
        collector,
        Reference::Object(Object::new(method_handle_class)?),
    );
    let call_site_class = thread.class("java.lang.invoke.CallSite").await?;
    let call_site = Value::new_object(collector, Reference::Object(Object::new(call_site_class)?));
    parameters.push(call_site.clone());
    parameters.push(method_handle.clone());
    let result = set_call_site_target_volatile(thread, parameters)?;
    assert_eq!(None, result);
    assert_eq!(method_handle, call_site.as_object_ref()?.value("target")?);
    Ok(())
}

#[tokio::test]
async fn test_static_field_base() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;
    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class.clone())?;
    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    let result = static_field_base(thread, parameters)?;
    assert_eq!(Some(class), result);
    Ok(())
}

#[tokio::test]
async fn test_static_field_offset() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;
    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;
    let value_string = "MAX_VALUE".to_object(&thread).await?;
    member_name.set_value("name", value_string)?;
    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    let result = static_field_offset(thread, parameters).await?;
    // The offset has the STATIC_FIELD_OFFSET_MASK set to indicate it's a static field
    assert_eq!(Some(Value::Long(1 | STATIC_FIELD_OFFSET_MASK)), result);
    Ok(())
}

#[tokio::test]
async fn test_resolve_0_field() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;

    // Use to_object to create a proper java.lang.Class object
    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;

    let name = "MAX_VALUE".to_object(&thread).await?;
    member_name.set_value("name", name)?;

    let type_object = Value::Object(None);
    member_name.set_value("type", type_object)?;

    let flags = MemberNameFlags::IS_FIELD.bits()
        | i32::from(FieldAccessFlags::PUBLIC.bits())
        | i32::from(FieldAccessFlags::STATIC.bits())
        | i32::from(FieldAccessFlags::FINAL.bits())
        | (i32::from(ReferenceKind::GetStatic.kind()) << 24);
    member_name.set_value("flags", Value::Int(flags))?;

    let caller_class = thread.class("java.lang.Object").await?;
    let caller = caller_class.to_object(&thread).await?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    parameters.push(caller);

    let result = resolve_0(thread, parameters).await?;
    assert!(result.is_some());
    Ok(())
}

#[tokio::test]
async fn test_resolve_1_field() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;

    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;

    let name = "MAX_VALUE".to_object(&thread).await?;
    member_name.set_value("name", name)?;

    let type_object = Value::Object(None);
    member_name.set_value("type", type_object)?;

    let flags = MemberNameFlags::IS_FIELD.bits()
        | i32::from(FieldAccessFlags::PUBLIC.bits())
        | i32::from(FieldAccessFlags::STATIC.bits())
        | i32::from(FieldAccessFlags::FINAL.bits())
        | (i32::from(ReferenceKind::GetStatic.kind()) << 24);
    member_name.set_value("flags", Value::Int(flags))?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    // caller (null)
    parameters.push(Value::Object(None));
    // speculative_resolve
    parameters.push(Value::from(false));

    let result = resolve_1(thread, parameters).await?;
    assert!(result.is_some());
    Ok(())
}

#[tokio::test]
async fn test_resolve_2_field() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;

    let class_object = thread.class("java.lang.Integer").await?;
    let class = class_object.to_object(&thread).await?;
    member_name.set_value("clazz", class)?;

    let name = "MAX_VALUE".to_object(&thread).await?;
    member_name.set_value("name", name)?;

    let type_object = Value::Object(None);
    member_name.set_value("type", type_object)?;

    let flags = MemberNameFlags::IS_FIELD.bits()
        | i32::from(FieldAccessFlags::PUBLIC.bits())
        | i32::from(FieldAccessFlags::STATIC.bits())
        | i32::from(FieldAccessFlags::FINAL.bits())
        | (i32::from(ReferenceKind::GetStatic.kind()) << 24);
    member_name.set_value("flags", Value::Int(flags))?;

    parameters.push(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ));
    // caller (null)
    parameters.push(Value::Object(None));
    // lookup_mode (TRUSTED = -1 for full access)
    parameters.push(Value::Int(-1));
    // speculative_resolve
    parameters.push(Value::from(false));

    let result = resolve_2(thread, parameters).await?;
    assert!(result.is_some());
    Ok(())
}

async fn member_name<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    name: &str,
    flags: i32,
    field: bool,
) -> Result<Value> {
    let member_name_class = thread.class("java.lang.invoke.MemberName").await?;
    let mut member_name = Object::new(member_name_class)?;
    let class = thread.class(class_name).await?;
    let class_object = class.to_object(thread).await?;
    member_name.set_value("clazz", class_object)?;
    member_name.set_value("name", name.to_object(thread).await?)?;
    let method_type = if field {
        Value::Object(None)
    } else {
        "()V".to_object(thread).await?
    };
    member_name.set_value("type", method_type)?;
    member_name.set_value("flags", Value::Int(flags))?;
    Ok(Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(member_name),
    ))
}

#[tokio::test]
async fn test_resolve_missing_members() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let method_flags =
        MemberNameFlags::IS_METHOD.bits() | (i32::from(ReferenceKind::InvokeVirtual.kind()) << 24);

    let holder = member_name(
        &thread,
        "java/lang/invoke/MethodHandle",
        "absent",
        method_flags,
        false,
    )
    .await?;
    assert!(
        resolve(
            thread.clone(),
            holder,
            None,
            &LookupModeFlags::TRUSTED,
            true
        )
        .await?
        .is_none()
    );

    let holder = member_name(
        &thread,
        "java/lang/invoke/MethodHandle",
        "absent",
        method_flags,
        false,
    )
    .await?;
    assert!(
        resolve(
            thread.clone(),
            holder,
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await
        .is_err()
    );

    let method = member_name(&thread, "java/lang/Integer", "absent", method_flags, false).await?;
    assert!(
        resolve(
            thread.clone(),
            method,
            None,
            &LookupModeFlags::TRUSTED,
            true
        )
        .await?
        .is_none()
    );

    let method = member_name(&thread, "java/lang/Integer", "absent", method_flags, false).await?;
    assert!(
        resolve(
            thread.clone(),
            method,
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await
        .is_err()
    );

    let field_flags =
        MemberNameFlags::IS_FIELD.bits() | (i32::from(ReferenceKind::GetField.kind()) << 24);
    let field = member_name(&thread, "java/lang/Integer", "absent", field_flags, true).await?;
    assert!(
        resolve(thread.clone(), field, None, &LookupModeFlags::TRUSTED, true)
            .await?
            .is_none()
    );

    let field = member_name(&thread, "java/lang/Integer", "absent", field_flags, true).await?;
    assert!(
        resolve(
            thread.clone(),
            field,
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await
        .is_err()
    );

    assert!(
        resolution_failure(true, InternalError("speculative".to_string()))
            .unwrap()
            .is_none()
    );
    assert!(resolution_failure(false, InternalError("non-speculative".to_string())).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_members_filters_interfaces_and_errors() -> Result<()> {
    let (vm, thread) = crate::test::java17_thread().await?;
    let gc = vm.garbage_collector();
    let ois_cls = thread
        .class("java/io/ObjectInputStream")
        .await?
        .to_object(&thread)
        .await?;
    let mn_arr_cls = thread.class("[Ljava/lang/invoke/MemberName;").await?;
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;

    let make_results = |n: usize| -> Result<Value> {
        let mut elems = Vec::with_capacity(n);
        for _ in 0..n {
            elems.push(Value::new_object(
                gc,
                Reference::Object(Object::new(mn_cls.clone())?),
            ));
        }
        Ok(Value::new_object(
            gc,
            Reference::try_from((mn_arr_cls.clone(), elems))?,
        ))
    };

    // Search methods across SUPERCLASSES + INTERFACES with match_name and match_sig filters
    let flags = MemberNameFlags::IS_METHOD.bits()
        | MemberNameFlags::IS_CONSTRUCTOR.bits()
        | MemberNameFlags::SUPERCLASSES.bits()
        | MemberNameFlags::INTERFACES.bits();
    let res = get_members(
        thread.clone(),
        Parameters::new(vec![
            ois_cls.clone(),
            "readInt".to_object(&thread).await?,
            "()I".to_object(&thread).await?,
            Value::Int(flags),
            Value::Object(None),
            Value::Int(0),
            make_results(5)?,
        ]),
    )
    .await?
    .expect("count");
    assert!(res.as_i32()? >= 1);

    // Search fields with match_name and match_sig filters (matching and non-matching)
    let int_cls = thread
        .class("java/lang/Integer")
        .await?
        .to_object(&thread)
        .await?;
    let f_count = get_members(
        thread.clone(),
        Parameters::new(vec![
            int_cls.clone(),
            "MAX_VALUE".to_object(&thread).await?,
            "I".to_object(&thread).await?,
            Value::Int(MemberNameFlags::IS_FIELD.bits()),
            Value::Object(None),
            Value::Int(0),
            make_results(4)?,
        ]),
    )
    .await?
    .expect("field count");
    assert_eq!(f_count.as_i32()?, 1);

    // Non-array results -> InternalError
    let non_arr = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    assert!(
        get_members(
            thread,
            Parameters::new(vec![
                int_cls,
                Value::Object(None),
                Value::Object(None),
                Value::Int(MemberNameFlags::IS_FIELD.bits()),
                Value::Object(None),
                Value::Int(0),
                non_arr,
            ]),
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_init_constructor_field_null_params_and_member_helpers() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let int_cls = thread
        .class("java/lang/Integer")
        .await?
        .to_object(&thread)
        .await?;
    let prim_int = thread.class("int").await?.to_object(&thread).await?;

    // 1. init with unknown ref object -> no-op
    let mn = Value::new_object(gc, Reference::Object(Object::new(mn_cls.clone())?));
    let plain = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    assert_eq!(
        init(thread.clone(), Parameters::new(vec![mn, plain])).await?,
        None
    );

    // 2. init_from_method with parameterTypes = null
    let mn_m = Value::new_object(gc, Reference::Object(Object::new(mn_cls.clone())?));
    let mut m_obj = Object::new(thread.class("java/lang/reflect/Method").await?)?;
    m_obj.set_value("clazz", int_cls.clone())?;
    m_obj.set_value("name", "intValue".to_object(&thread).await?)?;
    m_obj.set_value("returnType", prim_int.clone())?;
    m_obj.set_value("parameterTypes", Value::Object(None))?;
    m_obj.set_value(
        "modifiers",
        Value::Int(i32::from(MethodAccessFlags::PUBLIC.bits())),
    )?;
    assert_eq!(
        init(
            thread.clone(),
            Parameters::new(vec![mn_m, Value::new_object(gc, Reference::Object(m_obj))])
        )
        .await?,
        None
    );

    // 3. init_from_constructor with non-null AND null parameterTypes
    let ctor_cls = thread.class("java/lang/reflect/Constructor").await?;
    let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
    let ptypes = Value::new_object(
        gc,
        Reference::try_from((cls_arr_cls, vec![prim_int.clone()]))?,
    );
    for pt in [ptypes, Value::Object(None)] {
        let mn_c = Value::new_object(gc, Reference::Object(Object::new(mn_cls.clone())?));
        let mut c_obj = Object::new(ctor_cls.clone())?;
        c_obj.set_value("clazz", int_cls.clone())?;
        c_obj.set_value("parameterTypes", pt)?;
        c_obj.set_value(
            "modifiers",
            Value::Int(i32::from(MethodAccessFlags::PUBLIC.bits())),
        )?;
        assert_eq!(
            init(
                thread.clone(),
                Parameters::new(vec![mn_c, Value::new_object(gc, Reference::Object(c_obj))])
            )
            .await?,
            None
        );
    }

    // 4. init_from_field with non-static field & member_field_offset missing field + cached vmindex
    let mn_f = Value::new_object(gc, Reference::Object(Object::new(mn_cls.clone())?));
    let mut f_obj = Object::new(thread.class("java/lang/reflect/Field").await?)?;
    f_obj.set_value("clazz", int_cls.clone())?;
    f_obj.set_value("name", "value".to_object(&thread).await?)?;
    f_obj.set_value("type", prim_int)?;
    f_obj.set_value(
        "modifiers",
        Value::Int(i32::from(FieldAccessFlags::PRIVATE.bits())),
    )?;
    assert_eq!(
        init(
            thread.clone(),
            Parameters::new(vec![
                mn_f.clone(),
                Value::new_object(gc, Reference::Object(f_obj))
            ])
        )
        .await?,
        None
    );
    assert!(
        object_field_offset(thread.clone(), Parameters::new(vec![mn_f]))
            .await?
            .is_some()
    );

    // Cached vmindex fast return + missing field NoSuchFieldError
    let mut mn_cached = Object::new(mn_cls.clone())?;
    mn_cached.set_value(
        "vmindex",
        thread
            .object("java/lang/Long", "J", &[Value::Long(16)])
            .await?,
    )?;
    assert_eq!(
        object_field_offset(
            thread.clone(),
            Parameters::new(vec![Value::new_object(gc, Reference::Object(mn_cached))])
        )
        .await?,
        Some(Value::Long(16))
    );

    let mut mn_missing = Object::new(mn_cls)?;
    mn_missing.set_value("clazz", int_cls)?;
    mn_missing.set_value("name", "noSuchField".to_object(&thread).await?)?;
    mn_missing.set_value("type", "I".to_object(&thread).await?)?;
    assert!(
        object_field_offset(
            thread.clone(),
            Parameters::new(vec![Value::new_object(gc, Reference::Object(mn_missing))])
        )
        .await
        .is_err()
    );

    // get_named_con with null box_array
    assert_eq!(
        get_named_con(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Object(None)])
        )
        .await?,
        Some(Value::Int(0))
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_access_checks_matrix_and_type_aliases() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let str_cls = thread.class("java/lang/String").await?;
    let obj_cls = thread.class("java/lang/Object").await?;
    let int_cls = thread.class("java/lang/Integer").await?;
    let list_cls = thread.class("java/util/ArrayList").await?;

    // check_method_access matrix: TRUSTED, PUBLIC, caller=None, PRIVATE (same/diff), PROTECTED (same-pkg/sub/diff), PACKAGE (same-pkg/diff)
    assert!(
        check_method_access(
            &*thread,
            None,
            &str_cls,
            MethodAccessFlags::PRIVATE,
            LookupModeFlags::TRUSTED
        )
        .await?
    );
    assert!(
        check_method_access(
            &*thread,
            None,
            &str_cls,
            MethodAccessFlags::PUBLIC,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_method_access(
            &*thread,
            None,
            &str_cls,
            MethodAccessFlags::PRIVATE,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        check_method_access(
            &*thread,
            Some(&str_cls),
            &str_cls,
            MethodAccessFlags::PRIVATE,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_method_access(
            &*thread,
            Some(&int_cls),
            &str_cls,
            MethodAccessFlags::PRIVATE,
            LookupModeFlags::PRIVATE
        )
        .await?
    );
    assert!(
        check_method_access(
            &*thread,
            Some(&str_cls),
            &obj_cls,
            MethodAccessFlags::PROTECTED,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        check_method_access(
            &*thread,
            Some(&list_cls),
            &obj_cls,
            MethodAccessFlags::PROTECTED,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_method_access(
            &*thread,
            Some(&list_cls),
            &str_cls,
            MethodAccessFlags::PROTECTED,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        check_method_access(
            &*thread,
            Some(&int_cls),
            &str_cls,
            MethodAccessFlags::empty(),
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_method_access(
            &*thread,
            Some(&list_cls),
            &str_cls,
            MethodAccessFlags::empty(),
            LookupModeFlags::empty()
        )
        .await?
    );

    // check_field_access matrix
    assert!(
        check_field_access(
            &*thread,
            None,
            &str_cls,
            FieldAccessFlags::PRIVATE,
            LookupModeFlags::TRUSTED
        )
        .await?
    );
    assert!(
        check_field_access(
            &*thread,
            None,
            &str_cls,
            FieldAccessFlags::PUBLIC,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_field_access(
            &*thread,
            None,
            &str_cls,
            FieldAccessFlags::PRIVATE,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        check_field_access(
            &*thread,
            Some(str_cls.clone()),
            &str_cls,
            FieldAccessFlags::PRIVATE,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_field_access(
            &*thread,
            Some(int_cls.clone()),
            &str_cls,
            FieldAccessFlags::PRIVATE,
            LookupModeFlags::PRIVATE
        )
        .await?
    );
    assert!(
        check_field_access(
            &*thread,
            Some(list_cls.clone()),
            &obj_cls,
            FieldAccessFlags::PROTECTED,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_field_access(
            &*thread,
            Some(list_cls.clone()),
            &str_cls,
            FieldAccessFlags::PROTECTED,
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        check_field_access(
            &*thread,
            Some(int_cls),
            &str_cls,
            FieldAccessFlags::empty(),
            LookupModeFlags::empty()
        )
        .await?
    );
    assert!(
        !check_field_access(
            &*thread,
            Some(list_cls),
            &str_cls,
            FieldAccessFlags::empty(),
            LookupModeFlags::empty()
        )
        .await?
    );

    // check_type_aliases with null mirror, array mirror, and primitive mirror
    let str_arr = thread
        .class("[Ljava/lang/String;")
        .await?
        .to_object(&thread)
        .await?;
    let prim_arr = thread.class("[I").await?.to_object(&thread).await?;
    check_type_aliases(
        &*thread,
        &str_cls,
        &[Value::Object(None), str_arr, prim_arr],
        "method",
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn test_type_aliases_failure_and_constrain_across_loaders() -> Result<()> {
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, FieldType, JAVA_17, JavaString,
    };
    use ristretto_classloader::{Class, ClassLoader, ClassPath};

    let (vm, thread) = crate::test::thread().await?;
    let parent_loader = vm.class_loader().read().await.clone();
    let loader_a = ClassLoader::new("loaderA", ClassPath::from(&[] as &[&str]));
    loader_a.set_parent(Some(parent_loader.clone())).await;
    let loader_b = ClassLoader::new("loaderB", ClassPath::from(&[] as &[&str]));
    loader_b.set_parent(Some(parent_loader)).await;
    let obj_cls = thread.class("java/lang/Object").await?;
    let make_cls = |loader: &Arc<ClassLoader>, name: &str| -> Result<Arc<Class>> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class(name)?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let cf = ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            ..Default::default()
        };
        let cls = Class::from(Some(Arc::downgrade(loader)), cf)?;
        cls.set_parent(Some(obj_cls.clone()))?;
        cls.finalize_field_layout()?;
        Ok(cls)
    };
    let cls_a = make_cls(&loader_a, "com/example/AliasLoaderA")?;
    let cls_b = make_cls(&loader_b, "com/example/AliasLoaderB")?;
    loader_a.register(cls_a.clone()).await?;
    loader_b.register(cls_b.clone()).await?;
    let mirror_b = cls_b.to_object(&thread).await?;

    // cls_b is not visible from cls_a's loader -> LinkageError
    let err = check_type_aliases(&*thread, &cls_a, &[mirror_b], "method").await;
    assert!(matches!(
        err,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::LinkageError(_)
        ))
    ));

    // constrain_descriptor_types across two different class loaders with nested array type
    let arr_ty = FieldType::Array(Box::new(FieldType::Object(JavaString::from(
        "java/lang/String",
    ))));
    constrain_descriptor_types(
        Some(&cls_a),
        &cls_b,
        LookupModeFlags::PUBLIC,
        std::iter::once(&arr_ty),
    )?;
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_resolve_inherited_field_and_version_entrypoints() -> Result<()> {
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldType, JAVA_17,
    };
    use ristretto_classloader::Class;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;

    // Synthetic parent with package-private field + child inheriting it
    let mut cp_p = ConstantPool::default();
    let p_this = cp_p.add_class("pkg/ResolveParent")?;
    let obj_super = cp_p.add_class("java/lang/Object")?;
    let pf_name = cp_p.add_utf8("pkgField")?;
    let int_desc = cp_p.add_utf8("I")?;
    let p_cls = Class::from(
        None,
        ClassFile {
            version: JAVA_17,
            constant_pool: cp_p,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: p_this,
            super_class: obj_super,
            fields: vec![Field {
                access_flags: FieldAccessFlags::empty(),
                name_index: pf_name,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            }],
            ..Default::default()
        },
    )?;
    p_cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
    p_cls.finalize_field_layout()?;
    thread.register_class(p_cls.clone()).await?;

    let mut cp_c = ConstantPool::default();
    let c_this = cp_c.add_class("pkg/ResolveChild")?;
    let c_super = cp_c.add_class("pkg/ResolveParent")?;
    let c_cls = Class::from(
        None,
        ClassFile {
            version: JAVA_17,
            constant_pool: cp_c,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: c_this,
            super_class: c_super,
            ..Default::default()
        },
    )?;
    c_cls.set_parent(Some(p_cls.clone()))?;
    c_cls.finalize_field_layout()?;
    thread.register_class(c_cls.clone()).await?;

    // Inherited field resolution updates clazz to declaring parent & normalizes PutStatic -> PutField
    let mut mn = Object::new(mn_cls.clone())?;
    mn.set_value("clazz", c_cls.to_object(&thread).await?)?;
    mn.set_value("name", "pkgField".to_object(&thread).await?)?;
    mn.set_value("type", Value::Object(None))?;
    mn.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_FIELD.bits() | (i32::from(ReferenceKind::PutStatic.kind()) << 24),
        ),
    )?;
    let resolved = resolve(
        thread.clone(),
        Value::new_object(gc, Reference::Object(mn)),
        None,
        &LookupModeFlags::TRUSTED,
        false,
    )
    .await?
    .expect("resolved");
    assert_eq!(
        resolved
            .as_object_ref()?
            .value("clazz")?
            .as_object_ref()?
            .value("name")?
            .as_string()?,
        "pkg.ResolveParent"
    );

    // Package-private field denied from unrelated package ("inaccessible")
    let mut mn_deny = Object::new(mn_cls)?;
    mn_deny.set_value("clazz", p_cls.to_object(&thread).await?)?;
    mn_deny.set_value("name", "pkgField".to_object(&thread).await?)?;
    mn_deny.set_value("type", Value::Object(None))?;
    mn_deny.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_FIELD.bits() | (i32::from(ReferenceKind::GetField.kind()) << 24),
        ),
    )?;
    let list_cls = thread.class("java/util/ArrayList").await?;
    assert!(
        resolve(
            thread,
            Value::new_object(gc, Reference::Object(mn_deny)),
            Some(list_cls),
            &LookupModeFlags::empty(),
            false
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_resolve_version_entrypoints_null_and_non_null_callers() -> Result<()> {
    let (_vm8, thread8) = crate::test::java8_thread().await?;
    let f_flags =
        MemberNameFlags::IS_FIELD.bits() | (i32::from(ReferenceKind::GetStatic.kind()) << 24);
    let mn8 = member_name(&thread8, "java/lang/Integer", "MAX_VALUE", f_flags, true).await?;
    assert!(
        resolve_0(thread8, Parameters::new(vec![mn8, Value::Object(None)]))
            .await?
            .is_some()
    );

    let (_vm11, thread11) = crate::test::java11_thread().await?;
    let mn11 = member_name(&thread11, "java/lang/Integer", "MAX_VALUE", f_flags, true).await?;
    let caller11 = thread11
        .class("java/lang/Object")
        .await?
        .to_object(&thread11)
        .await?;
    assert!(
        resolve_1(
            thread11,
            Parameters::new(vec![mn11, caller11, Value::from(false)])
        )
        .await?
        .is_some()
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_resolve_object_lambda_and_loaded_default_interface() -> Result<()> {
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_17};
    use ristretto_classloader::Class;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let obj_mirror = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let m_flags = MemberNameFlags::IS_METHOD.bits()
        | (i32::from(ReferenceKind::InvokeInterface.kind()) << 24);

    // 1. Resolve lambda$ method on java/lang/Object -> finds Function lambda and updates clazz
    let func_cls = thread.class("java/util/function/Function").await?;
    if let Some(m) = func_cls
        .methods()
        .into_iter()
        .find(|m| m.name().starts_with("lambda$andThen"))
    {
        let mut mn = Object::new(mn_cls.clone())?;
        mn.set_value("clazz", obj_mirror.clone())?;
        mn.set_value("name", m.name().to_object(&thread).await?)?;
        mn.set_value("type", m.descriptor().to_object(&thread).await?)?;
        mn.set_value(
            "flags",
            Value::Int(
                MemberNameFlags::IS_METHOD.bits()
                    | (i32::from(ReferenceKind::InvokeSpecial.kind()) << 24),
            ),
        )?;
        let resolved = resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(mn)),
            None,
            &LookupModeFlags::TRUSTED,
            false,
        )
        .await?;
        assert!(resolved.is_some());
    }

    // Missing lambda$ on java/lang/Object returns None when speculative
    let mut miss_lam = Object::new(mn_cls.clone())?;
    miss_lam.set_value("clazz", obj_mirror.clone())?;
    miss_lam.set_value("name", "lambda$absent$9".to_object(&thread).await?)?;
    miss_lam.set_value("type", "()V".to_object(&thread).await?)?;
    miss_lam.set_value("flags", Value::Int(m_flags))?;
    assert!(
        resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(miss_lam)),
            None,
            &LookupModeFlags::TRUSTED,
            true
        )
        .await?
        .is_none()
    );

    // 2. Loaded default interface method resolved via search_all_loaded_interfaces on java/lang/Object
    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class("TestLoadedDefaultResolve")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let m_name = cp.add_utf8("uniqueLoadedDefaultOp")?;
    let m_desc = cp.add_utf8("()V")?;
    let iface = Class::from(
        None,
        ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::INTERFACE
                | ClassAccessFlags::ABSTRACT,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: Vec::new(),
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(iface).await?;

    let mut def_mn = Object::new(mn_cls.clone())?;
    def_mn.set_value("clazz", obj_mirror.clone())?;
    def_mn.set_value("name", "uniqueLoadedDefaultOp".to_object(&thread).await?)?;
    def_mn.set_value("type", "()V".to_object(&thread).await?)?;
    def_mn.set_value("flags", Value::Int(m_flags))?;
    assert!(
        resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(def_mn)),
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await?
        .is_some()
    );

    // 3. Completely missing non-lambda method on java/lang/Object returns None when speculative
    let mut miss_obj = Object::new(mn_cls)?;
    miss_obj.set_value("clazz", obj_mirror)?;
    miss_obj.set_value("name", "noSuchMethodAnywhere".to_object(&thread).await?)?;
    miss_obj.set_value("type", "()V".to_object(&thread).await?)?;
    miss_obj.set_value("flags", Value::Int(m_flags))?;
    assert!(
        resolve(
            thread,
            Value::new_object(gc, Reference::Object(miss_obj)),
            None,
            &LookupModeFlags::TRUSTED,
            true
        )
        .await?
        .is_none()
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_resolve_edge_cases_array_types_access_denied_and_object_fallbacks() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let str_mirror = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let obj_mirror = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let list_cls = thread.class("java/util/ArrayList").await?;

    // 1. Unsupported MemberNameFlags (IS_TYPE) -> InternalError
    let mut bad_flags = Object::new(mn_cls.clone())?;
    bad_flags.set_value("clazz", obj_mirror.clone())?;
    bad_flags.set_value("name", "x".to_object(&thread).await?)?;
    bad_flags.set_value("flags", Value::Int(MemberNameFlags::IS_TYPE.bits()))?;
    assert!(
        resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(bad_flags)),
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await
        .is_err()
    );

    // 2. Unsupported type class (Object) and Class[] type errors
    let m_flags =
        MemberNameFlags::IS_METHOD.bits() | (i32::from(ReferenceKind::InvokeStatic.kind()) << 24);
    for bad_ty in [
        Value::new_object(
            gc,
            Reference::try_from((cls_arr_cls.clone(), vec![int_mirror, str_mirror.clone()]))?,
        ),
        Value::new_object(gc, Reference::try_from((cls_arr_cls, Vec::<Value>::new()))?),
        thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?,
    ] {
        let mut mn = Object::new(mn_cls.clone())?;
        mn.set_value("clazz", str_mirror.clone())?;
        mn.set_value("name", "length".to_object(&thread).await?)?;
        mn.set_value("type", bad_ty)?;
        mn.set_value("flags", Value::Int(m_flags))?;
        assert!(
            resolve(
                thread.clone(),
                Value::new_object(gc, Reference::Object(mn)),
                None,
                &LookupModeFlags::TRUSTED,
                false
            )
            .await
            .is_err()
        );
    }

    // 3. Method access denied (private, speculative vs non-speculative) + InvokeStatic on non-static method
    let simple_cls = thread.class("Simple").await?.to_object(&thread).await?;
    let priv_flags =
        MemberNameFlags::IS_METHOD.bits() | (i32::from(ReferenceKind::InvokeSpecial.kind()) << 24);
    for spec in [true, false] {
        let mut mn = Object::new(mn_cls.clone())?;
        mn.set_value("clazz", simple_cls.clone())?;
        mn.set_value("name", "getPrivateValue".to_object(&thread).await?)?;
        mn.set_value("type", "()I".to_object(&thread).await?)?;
        mn.set_value("flags", Value::Int(priv_flags))?;
        let r = resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(mn)),
            Some(list_cls.clone()),
            &LookupModeFlags::empty(),
            spec,
        )
        .await;
        if spec {
            assert!(r?.is_none());
        } else {
            assert!(r.is_err());
        }
    }
    let mut non_static = Object::new(mn_cls.clone())?;
    non_static.set_value("clazz", str_mirror)?;
    non_static.set_value("name", "length".to_object(&thread).await?)?;
    non_static.set_value("type", "()I".to_object(&thread).await?)?;
    non_static.set_value("flags", Value::Int(m_flags))?;
    assert!(
        resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(non_static)),
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await
        .is_err()
    );

    // 4. Object fallback resolving Collection.stream() via String descriptor
    let mut stream_mn = Object::new(mn_cls.clone())?;
    stream_mn.set_value("clazz", obj_mirror)?;
    stream_mn.set_value("name", "stream".to_object(&thread).await?)?;
    stream_mn.set_value(
        "type",
        "()Ljava/util/stream/Stream;".to_object(&thread).await?,
    )?;
    stream_mn.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_METHOD.bits()
                | (i32::from(ReferenceKind::InvokeInterface.kind()) << 24),
        ),
    )?;
    assert!(
        resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(stream_mn)),
            None,
            &LookupModeFlags::TRUSTED,
            false
        )
        .await?
        .is_some()
    );

    // 5. Private field access denied (speculative vs non-speculative)
    let f_flags =
        MemberNameFlags::IS_FIELD.bits() | (i32::from(ReferenceKind::PutField.kind()) << 24);
    for spec in [true, false] {
        let mut mn = Object::new(mn_cls.clone())?;
        mn.set_value("clazz", simple_cls.clone())?;
        mn.set_value("name", "privateValue".to_object(&thread).await?)?;
        mn.set_value("type", Value::Object(None))?;
        mn.set_value("flags", Value::Int(f_flags))?;
        let r = resolve(
            thread.clone(),
            Value::new_object(gc, Reference::Object(mn)),
            Some(list_cls.clone()),
            &LookupModeFlags::empty(),
            spec,
        )
        .await;
        if spec {
            assert!(r?.is_none());
        } else {
            assert!(r.is_err());
        }
    }
    Ok(())
}
