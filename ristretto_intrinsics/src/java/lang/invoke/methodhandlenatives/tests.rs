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
