use super::dispatch::{is_same_or_subclass_of, object_return_class_name};
use super::holder::{
    direct_constructor_instance_class, dispatch_holder_method, extract_target_and_bound_args,
    is_holder_class, method_handle_return_class,
};
use super::lambda_form::{
    box_primitive, get_object_class_name, get_zero_value, interpret_lambda_form, is_object_type,
    is_primitive_basic_type, is_primitive_class_mirror, member_name_param_is_primitive,
    method_type_param_is_primitive, named_function_param_is_primitive,
    resolve_lambda_form_argument,
};
use super::*;
use crate::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_17,
    JavaString, MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{Class, Object, Reference};
use ristretto_types::{JavaObject, VM};

/// Helper function to create a minimal `MemberName` object for testing
async fn create_test_member_name<T: Thread + 'static>(
    thread: &T,
    class_name: &str,
    member_name: &str,
    descriptor: &str,
    reference_kind: ReferenceKind,
) -> Result<Value> {
    let member_class = thread.class("java/lang/invoke/MemberName").await?;
    let member = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(member_class)?),
    );

    // Set up the MemberName fields
    let class_name_string = class_name.replace('/', ".");
    let class_object = thread
        .invoke(
            "java/lang/Class",
            "forName(Ljava/lang/String;)Ljava/lang/Class;",
            &[class_name_string.to_object(thread).await?],
        )
        .await?
        .unwrap_or(Value::Object(None));

    // Create a MethodType from the descriptor
    let method_type = thread
        .invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &[descriptor.to_object(thread).await?, Value::Object(None)],
        )
        .await?
        .unwrap_or(Value::Object(None));

    let name = member_name.to_object(thread).await?;
    {
        let mut object = member.as_object_mut()?;
        object.set_value("clazz", class_object)?;
        object.set_value("name", name)?;
        object.set_value("type", method_type)?;

        // Calculate flags with reference kind and IS_METHOD flag
        let mut flags =
            i32::from(reference_kind.kind()) << MemberNameFlags::REFERENCE_KIND_SHIFT.bits();

        // Set IS_METHOD flag for method invocations
        if matches!(
            reference_kind,
            ReferenceKind::InvokeVirtual
                | ReferenceKind::InvokeStatic
                | ReferenceKind::InvokeSpecial
                | ReferenceKind::InvokeInterface
        ) {
            flags |= MemberNameFlags::IS_METHOD.bits();
        }
        object.set_value("flags", Value::Int(flags))?;
    }

    Ok(member)
}

/// Helper function to register a mock `MethodHandle` class with a "member" field
async fn register_method_handle_class<T: Thread + 'static>(thread: &T) -> Result<Arc<Class>> {
    let class_name = "java/lang/invoke/MethodHandle";
    let mut constant_pool = ConstantPool::new();
    let this_class = constant_pool.add_class(class_name)?;
    let super_class = constant_pool.add_class("java/lang/Object")?;
    let member_name_index = constant_pool.add_utf8("member")?;
    let member_descriptor_index = constant_pool.add_utf8("Ljava/lang/invoke/MemberName;")?;

    let field = Field {
        access_flags: FieldAccessFlags::PUBLIC,
        name_index: member_name_index,
        descriptor_index: member_descriptor_index,
        field_type: FieldType::Object(JavaString::from("java/lang/invoke/MemberName")),
        attributes: vec![],
    };

    let class_file = ClassFile {
        version: JAVA_17,
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT,
        this_class,
        super_class,
        fields: vec![field],
        ..Default::default()
    };

    let vm = thread.vm()?;
    let class_loader = vm.class_loader().read().await.clone();
    let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
    class_loader.register(class.clone()).await?;
    Ok(class)
}

#[tokio::test]
async fn test_invoke() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/Integer",
        "valueOf",
        "(Ljava/lang/String;)Ljava/lang/Integer;",
        ReferenceKind::InvokeStatic,
    )
    .await?;

    let mh_class = register_method_handle_class(&thread).await?;
    let method_handle = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(mh_class)?),
    );
    method_handle.as_object_mut()?.set_value("member", member)?;

    let arg = "42".to_object(&thread).await?;

    // For signature polymorphic methods, push method_handle first, then individual arguments
    let mut parameters = Parameters::default();
    parameters.push(method_handle);
    parameters.push(arg);

    let result = invoke(thread, parameters).await;
    assert!(result.is_ok(), "invoke failed: {result:?}");
    Ok(())
}

#[tokio::test]
async fn test_invoke_basic() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/Integer",
        "valueOf",
        "(Ljava/lang/String;)Ljava/lang/Integer;",
        ReferenceKind::InvokeStatic,
    )
    .await?;

    let mh_class = register_method_handle_class(&thread).await?;
    let method_handle = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(mh_class)?),
    );
    method_handle.as_object_mut()?.set_value("member", member)?;

    let arg = "42".to_object(&thread).await?;

    // For signature polymorphic methods, push method_handle first, then individual arguments
    let mut parameters = Parameters::default();
    parameters.push(method_handle);
    parameters.push(arg);

    let result = invoke_basic(thread, parameters).await;
    assert!(result.is_ok(), "invoke_basic failed: {result:?}");
    Ok(())
}

#[tokio::test]
async fn test_invoke_exact() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/String",
        "valueOf",
        "(Ljava/lang/Object;)Ljava/lang/String;",
        ReferenceKind::InvokeStatic,
    )
    .await?;

    let mh_class = register_method_handle_class(&thread).await?;
    let method_handle = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(mh_class)?),
    );
    method_handle.as_object_mut()?.set_value("member", member)?;

    let args_class = thread.class("[Ljava/lang/Object;").await?;
    let int_object = thread
        .object("java/lang/Integer", "I", &[Value::Int(42)])
        .await?;
    let args = vec![int_object];
    let reference = Reference::try_from((args_class, args))?;
    let arguments = Value::new_object(thread.vm()?.garbage_collector(), reference);

    let mut parameters = Parameters::default();
    parameters.push(method_handle);
    parameters.push(arguments);

    let result = invoke_exact(thread, parameters).await;
    assert!(result.is_ok(), "invoke_exact failed: {result:?}");
    Ok(())
}

#[tokio::test]
async fn test_link_to_static() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/Integer",
        "valueOf",
        "(I)Ljava/lang/Integer;",
        ReferenceKind::InvokeStatic,
    )
    .await?;

    let mut parameters = Parameters::default();
    parameters.push(Value::Int(42));
    parameters.push(member);

    let result = link_to_static(thread, parameters).await;
    assert!(result.is_ok());
    Ok(())
}

#[tokio::test]
async fn test_link_to_virtual() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let string_object = "test".to_object(&thread).await?;

    let member = create_test_member_name(
        &thread,
        "java/lang/String",
        "toString",
        "()Ljava/lang/String;",
        ReferenceKind::InvokeVirtual,
    )
    .await?;

    let mut parameters = Parameters::default();
    parameters.push(string_object);
    parameters.push(member);

    let result = link_to_virtual(thread, parameters).await;
    assert!(result.is_ok());
    Ok(())
}

#[tokio::test]
async fn test_link_to_interface() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let empty_values: &[Value] = &[];
    let list_object = thread
        .object("java/util/ArrayList", "", empty_values)
        .await?;

    let member = create_test_member_name(
        &thread,
        "java/util/ArrayList",
        "size",
        "()I",
        ReferenceKind::InvokeVirtual,
    )
    .await?;

    let mut parameters = Parameters::default();
    parameters.push(list_object);
    parameters.push(member);

    let result = link_to_interface(thread, parameters).await;
    assert!(result.is_ok());
    Ok(())
}

#[tokio::test]
async fn test_link_to_native() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/Integer",
        "valueOf",
        "(I)Ljava/lang/Integer;",
        ReferenceKind::InvokeStatic,
    )
    .await?;

    let mut parameters = Parameters::default();
    parameters.push(Value::Int(42));
    parameters.push(member);

    let result = link_to_native(thread, parameters).await;
    assert!(result.is_ok());
    Ok(())
}

#[tokio::test]
async fn static_lambda_targets_resolve_through_a_captured_interface() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let predicate_class = thread.class("java/util/function/Predicate").await?;
    let signature = "(Ljava/lang/Object;Ljava/lang/Object;)Z";
    let implementation = predicate_class
        .methods()
        .into_iter()
        .find(|method| {
            method.is_static()
                && method.name().starts_with("lambda$isEqual")
                && method.descriptor() == signature
        })
        .expect("Predicate.isEqual lambda implementation");
    let value = "sample".to_object(&thread).await?;
    let predicate = thread
        .try_invoke(
            "java/util/function/Predicate",
            "isEqual(Ljava/lang/Object;)Ljava/util/function/Predicate;",
            std::slice::from_ref(&value),
        )
        .await?;
    let member = create_test_member_name(
        &thread,
        "java/lang/Object",
        implementation.name(),
        signature,
        ReferenceKind::InvokeStatic,
    )
    .await?;
    for (arguments, expected) in [
        (vec![predicate.clone(), predicate.clone()], true),
        (vec![value.clone(), predicate], false),
    ] {
        assert_eq!(
            call_method_handle_target(thread.clone(), &member, arguments).await?,
            Value::from(expected)
        );
    }
    let missing = call_method_handle_target(thread, &member, vec![value.clone(), value]).await;
    assert!(
        matches!(missing, Err(InternalError(message)) if message.contains("Static lambda method not found"))
    );
    Ok(())
}

#[tokio::test]
async fn lambda_form_zeros_match_their_basic_types() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread
        .class("java/lang/invoke/LambdaForm$BasicType")
        .await?;
    for (name, ordinal, zero) in [
        ("L_TYPE", 0, Value::Object(None)),
        ("I_TYPE", 1, Value::Int(0)),
        ("J_TYPE", 2, Value::Long(0)),
        ("F_TYPE", 3, Value::Float(0.0)),
        ("D_TYPE", 4, Value::Double(0.0)),
        ("V_TYPE", 5, Value::Object(None)),
    ] {
        for basic_type in [Value::Int(ordinal), class.static_value(name)?] {
            assert_eq!(get_zero_value(&basic_type), zero, "{name}");
            assert_eq!(is_object_type(&basic_type), name == "L_TYPE", "{name}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn lambda_form_constant_arguments_retain_their_primitive_values() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    for (value, wrapper) in [
        (Value::Int(-120), "java/lang/Integer"),
        (Value::Long(i64::MAX - 1), "java/lang/Long"),
        (Value::Float(-1.5), "java/lang/Float"),
        (Value::Double(1.0 / 16.0), "java/lang/Double"),
    ] {
        let boxed = box_primitive(&thread, value.clone()).await?;
        assert_eq!(get_object_class_name(&boxed).as_deref(), Some(wrapper));
        assert_eq!(resolve_lambda_form_argument(&boxed, &[], true)?, value);
        assert_eq!(resolve_lambda_form_argument(&boxed, &[], false)?, boxed);
    }
    for value in [Value::Object(None), "reference".to_object(&thread).await?] {
        assert_eq!(box_primitive(&thread, value.clone()).await?, value);
        assert_eq!(resolve_lambda_form_argument(&value, &[], true)?, value);
        assert_eq!(resolve_lambda_form_argument(&value, &[], false)?, value);
    }
    Ok(())
}

#[tokio::test]
async fn resolved_field_handles_read_and_write_the_declaring_storage() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let lookup = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?
        .static_value("IMPL_LOOKUP")?;
    let simple = thread.class("Simple").await?.to_object(&thread).await?;
    let int_type = thread
        .class("java/lang/Integer")
        .await?
        .static_value("TYPE")?;
    let receiver = thread.object("Simple", "", &[] as &[Value]).await?;
    for (field, getter, setter, args) in [
        (
            "publicValue",
            "findGetter",
            "findSetter",
            vec![receiver.clone()],
        ),
        ("ANSWER", "findStaticGetter", "findStaticSetter", Vec::new()),
    ] {
        let lookup_args = [
            lookup.clone(),
            simple.clone(),
            field.to_object(&thread).await?,
            int_type.clone(),
        ];
        let signature =
            "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;";
        let read = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                &format!("{getter}{signature}"),
                &lookup_args,
            )
            .await?;
        let write = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                &format!("{setter}{signature}"),
                &lookup_args,
            )
            .await?;
        let read = read.as_object_ref()?.value("member")?;
        let write = write.as_object_ref()?.value("member")?;
        let mut assignment = args.clone();
        assignment.push(Value::Int(73));
        assert!(
            call_method_handle_target(thread.clone(), &write, assignment)
                .await?
                .is_null()
        );
        assert_eq!(
            call_method_handle_target(thread.clone(), &read, args).await?,
            Value::Int(73)
        );
    }
    assert_eq!(
        thread
            .try_invoke("Simple", "getPublicValue()I", &[receiver])
            .await?,
        Value::Int(73)
    );
    assert_eq!(
        thread
            .try_invoke("Simple", "getAnswer()I", &[] as &[Value])
            .await?,
        Value::Int(73)
    );
    Ok(())
}

#[tokio::test]
async fn constructor_members_initialize_the_requested_instance() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let name = "java/lang/Exception";
    let message = "from constructor".to_object(&thread).await?;
    // A serialization constructor can allocate a subclass and run only its parent's initializer.
    for (descriptor, expected) in [
        ("(Ljava/lang/String;)V", name),
        (
            "(Ljava/lang/String;)Ljava/lang/RuntimeException;",
            "java/lang/RuntimeException",
        ),
    ] {
        let member = create_test_member_name(
            &thread,
            name,
            "<init>",
            descriptor,
            ReferenceKind::NewInvokeSpecial,
        )
        .await?;
        let object =
            call_method_handle_target(thread.clone(), &member, vec![message.clone()]).await?;
        assert_eq!(object.as_object_ref()?.class().name(), expected);
        assert_eq!(
            thread
                .try_invoke(
                    "java/lang/Throwable",
                    "getMessage()Ljava/lang/String;",
                    &[object]
                )
                .await?
                .as_string()?,
            "from constructor"
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_constructor_class_helpers() -> Result<()> {
    assert_eq!(
        Some("java/lang/String".to_string()),
        object_return_class_name("(I)Ljava/lang/String;")
    );
    assert_eq!(None, object_return_class_name("(I)V"));
    assert_eq!(None, object_return_class_name("invalid"));

    let (_vm, thread) = crate::test::thread().await?;
    let object_class = thread.class("java/lang/Object").await?;
    let string_class = thread.class("java/lang/String").await?;
    assert!(is_same_or_subclass_of(&string_class, &object_class)?);
    assert!(is_same_or_subclass_of(&string_class, &string_class)?);
    assert!(!is_same_or_subclass_of(&object_class, &string_class)?);

    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let object = Value::new_object(collector, Reference::Object(Object::new(object_class)?));
    assert_eq!(None, direct_constructor_instance_class(&object)?);
    assert_eq!(None, method_handle_return_class(&object)?);

    let constructor_class = thread
        .class("java/lang/invoke/DirectMethodHandle$Constructor")
        .await?;
    let constructor = Value::new_object(
        collector,
        Reference::Object(Object::new(constructor_class)?),
    );
    assert_eq!(None, direct_constructor_instance_class(&constructor)?);

    let method_handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
    let method_handle = Value::new_object(
        collector,
        Reference::Object(Object::new(method_handle_class)?),
    );
    assert_eq!(None, method_handle_return_class(&method_handle)?);
    Ok(())
}

#[tokio::test]
async fn bound_array_fill_preserves_null_and_mixed_primitive_arguments() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;
    let fill_type = thread.try_invoke(
        "java/lang/invoke/MethodType",
        "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
        &["([JIIJ)V".to_object(&thread).await?, Value::Object(None)],
    ).await?;
    let fill = thread.try_invoke(
        "java/lang/invoke/MethodHandles$Lookup",
        "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
        &[lookup, thread.class("java/util/Arrays").await?.to_object(&thread).await?,
            "fill".to_object(&thread).await?, fill_type],
    ).await?;
    let values = vec![
        Value::Object(None),
        thread
            .object("java/lang/Integer", "I", &[Value::Int(1)])
            .await?,
        thread
            .object("java/lang/Integer", "I", &[Value::Int(3)])
            .await?,
        thread
            .object("java/lang/Long", "J", &[Value::Long(141)])
            .await?,
    ];
    let arguments = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::try_from((thread.class("[Ljava/lang/Object;").await?, values))?,
    );
    let bound = thread.try_invoke(
        "java/lang/invoke/MethodHandles",
        "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
        &[fill.clone(), Value::Int(0), arguments],
    ).await?;
    let handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
    let (target, captured) = extract_target_and_bound_args(&bound, &handle_class, 0, 10)?;
    assert_eq!(target, fill.as_object_ref()?.value("member")?);
    assert_eq!(
        captured,
        [
            Value::Object(None),
            Value::Int(1),
            Value::Int(3),
            Value::Long(141)
        ]
    );
    assert!(
        matches!(extract_target_and_bound_args(&bound, &handle_class, 0, 0), Err(InternalError(message)) if message.contains("Maximum depth"))
    );
    Ok(())
}

#[tokio::test]
async fn test_invoke_exact_propagates_system_exit_through_bound_method_handle() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;
    let system_class = thread
        .class("java/lang/System")
        .await?
        .to_object(&thread)
        .await?;
    let exit_name = "exit".to_object(&thread).await?;
    let void_class = thread.class("void").await?.to_object(&thread).await?;
    let int_class = thread.class("int").await?.to_object(&thread).await?;
    let exit_type = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            &[void_class, int_class],
        )
        .await?;
    let exit_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, system_class, exit_name, exit_type],
        )
        .await?;
    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let boxed_code = thread
        .object("java/lang/Integer", "I", &[Value::Int(13)])
        .await?;
    let bound_args = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::try_from((object_array_class, vec![boxed_code]))?,
    );
    let bound_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
            &[exit_mh, Value::Int(0), bound_args],
        )
        .await?;

    let result = invoke_exact(thread, Parameters::new(vec![bound_mh])).await;
    assert!(
        matches!(result, Err(ristretto_types::Error::Exit(13))),
        "expected Error::Exit(13), got {result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_holder_predicates_constants_and_fallbacks() -> Result<()> {
    for name in [
        "java/lang/invoke/DirectMethodHandle$Holder",
        "java.lang.invoke.DelegatingMethodHandle$Holder",
        "java/lang/invoke/Invokers$Holder",
        "java/lang/invoke/LambdaForm$Holder",
        "java/lang/invoke/VarHandleGuards",
        "java/lang/invoke/LambdaForm$MH",
    ] {
        assert!(is_holder_class(name), "{name}");
    }
    assert!(!is_holder_class("java/lang/String"));

    let (_vm, thread) = crate::test::thread().await?;
    assert!(
        dispatch_holder_method(thread.clone(), "invokeStatic", Vec::new())
            .await
            .is_err()
    );
    assert_eq!(
        dispatch_holder_method(thread.clone(), "invokeStatic", vec![Value::Int(7)]).await?,
        Value::Int(7)
    );
    assert_eq!(
        dispatch_holder_method(thread.clone(), "constant_L", vec![Value::Int(9)]).await?,
        Value::Int(9)
    );
    let text = "hello".to_object(&thread).await?;
    assert_eq!(
        dispatch_holder_method(thread.clone(), "constant_I", vec![text.clone()]).await?,
        text
    );

    // Exercise constant-carrier BoundMethodHandle extraction for I, J, F, D, L.
    for (holder_name, type_class_name, value) in [
        (
            "constant_I",
            "java/lang/Integer",
            thread
                .object("java/lang/Integer", "I", &[Value::Int(55)])
                .await?,
        ),
        (
            "constant_J",
            "java/lang/Long",
            thread
                .object("java/lang/Long", "J", &[Value::Long(66)])
                .await?,
        ),
        (
            "constant_F",
            "java/lang/Float",
            thread
                .object("java/lang/Float", "F", &[Value::Float(1.5)])
                .await?,
        ),
        (
            "constant_D",
            "java/lang/Double",
            thread
                .object("java/lang/Double", "D", &[Value::Double(2.5)])
                .await?,
        ),
    ] {
        let primitive_type = thread.class(type_class_name).await?.static_value("TYPE")?;
        let constant_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[primitive_type, value],
            )
            .await?;
        let extracted =
            dispatch_holder_method(thread.clone(), holder_name, vec![constant_mh]).await?;
        assert!(!extracted.is_null(), "{holder_name}");
    }

    let handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
    let plain_obj = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    assert!(extract_target_and_bound_args(&plain_obj, &handle_class, 0, 10).is_err());
    Ok(())
}

#[tokio::test]
async fn test_holder_new_invoke_special_and_direct_fallback() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    // DirectMethodHandle fallback without form and newInvokeSpecial dispatch.
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;
    let sb_class = thread
        .class("java/lang/StringBuilder")
        .await?
        .to_object(&thread)
        .await?;
    let void_type = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["()V".to_object(&thread).await?, Value::Object(None)],
        )
        .await?;
    let ctor_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, sb_class, void_type],
        )
        .await?;
    let created =
        dispatch_holder_method(thread.clone(), "newInvokeSpecial", vec![ctor_mh.clone()]).await?;
    assert_eq!(
        created.as_object_ref()?.class().name(),
        "java/lang/StringBuilder"
    );

    // Clear form to force DirectMethodHandle fallback in dispatch_holder_method.
    ctor_mh
        .as_object_mut()?
        .set_value("form", Value::Object(None))?;
    let created_fallback = dispatch_holder_method(thread, "invokeStatic", vec![ctor_mh]).await?;
    assert_eq!(
        created_fallback.as_object_ref()?.class().name(),
        "java/lang/StringBuilder"
    );
    Ok(())
}

#[tokio::test]
async fn test_dispatch_error_and_special_paths() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    // Holder class dispatch via call_method_handle_target.
    let holder_member = create_test_member_name(
        &thread,
        "java/lang/invoke/DirectMethodHandle$Holder",
        "constant_L",
        "()Ljava/lang/Object;",
        ReferenceKind::InvokeStatic,
    )
    .await?;
    assert_eq!(
        call_method_handle_target(thread.clone(), &holder_member, vec![Value::Int(42)]).await?,
        Value::Int(42)
    );

    // Null receiver on GetField throws NullPointerException.
    let lookup = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?
        .static_value("IMPL_LOOKUP")?;
    let simple = thread.class("Simple").await?.to_object(&thread).await?;
    let int_type = thread
        .class("java/lang/Integer")
        .await?
        .static_value("TYPE")?;
    let getter_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, simple, "publicValue".to_object(&thread).await?, int_type],
        )
        .await?;
    let getter_member = getter_mh.as_object_ref()?.value("member")?;
    assert!(
        call_method_handle_target(thread.clone(), &getter_member, vec![Value::Object(None)])
            .await
            .is_err()
    );

    // InvokeVirtual missing/null receiver errors.
    let virtual_member = create_test_member_name(
        &thread,
        "java/lang/String",
        "toString",
        "()Ljava/lang/String;",
        ReferenceKind::InvokeVirtual,
    )
    .await?;
    assert!(
        call_method_handle_target(thread.clone(), &virtual_member, Vec::new())
            .await
            .is_err()
    );
    assert!(
        call_method_handle_target(thread.clone(), &virtual_member, vec![Value::Object(None)])
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_dispatch_special_and_invalid_member_types() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    // InvokeSpecial missing receiver, null receiver, valid non-constructor, and <init> on receiver.
    let special_member = create_test_member_name(
        &thread,
        "java/lang/String",
        "toString",
        "()Ljava/lang/String;",
        ReferenceKind::InvokeSpecial,
    )
    .await?;
    assert!(
        call_method_handle_target(thread.clone(), &special_member, Vec::new())
            .await
            .is_err()
    );
    assert!(
        call_method_handle_target(thread.clone(), &special_member, vec![Value::Object(None)])
            .await
            .is_err()
    );
    let sample = "abc".to_object(&thread).await?;
    assert_eq!(
        call_method_handle_target(thread.clone(), &special_member, vec![sample])
            .await?
            .as_string()?,
        "abc"
    );

    let init_member = create_test_member_name(
        &thread,
        "java/lang/Object",
        "<init>",
        "()V",
        ReferenceKind::InvokeSpecial,
    )
    .await?;
    let uninit = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(thread.class("java/lang/Object").await?)?),
    );
    let inited = call_method_handle_target(thread.clone(), &init_member, vec![uninit]).await?;
    assert!(!inited.is_null());

    // MemberName unknown type class & missing type/descriptor errors.
    let bad_type_member = create_test_member_name(
        &thread,
        "java/lang/String",
        "toString",
        "()Ljava/lang/String;",
        ReferenceKind::InvokeVirtual,
    )
    .await?;
    bad_type_member
        .as_object_mut()?
        .set_value("type", "not-a-method-type".to_object(&thread).await?)?;
    assert!(
        call_method_handle_target(thread.clone(), &bad_type_member, Vec::new())
            .await
            .is_err()
    );
    bad_type_member
        .as_object_mut()?
        .set_value("type", Value::Object(None))?;
    assert!(
        call_method_handle_target(thread, &bad_type_member, Vec::new())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_lambda_form_wrapper_unboxing_and_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let text = "not-basic-type".to_object(&thread).await?;
    assert_eq!(get_zero_value(&text), Value::Object(None));
    assert!(!is_object_type(&text));
    assert_eq!(get_zero_value(&Value::Int(99)), Value::Object(None));
    assert!(!is_object_type(&Value::Int(99)));
    assert_eq!(
        resolve_lambda_form_argument(&Value::Int(5), &[], true)?,
        Value::Int(5)
    );

    for boxed in [
        thread
            .object("java/lang/Boolean", "Z", &[Value::Int(1)])
            .await?,
        thread
            .object("java/lang/Byte", "B", &[Value::Int(7)])
            .await?,
        thread
            .object("java/lang/Short", "S", &[Value::Int(9)])
            .await?,
        thread
            .object("java/lang/Character", "C", &[Value::Int(65)])
            .await?,
    ] {
        assert!(matches!(
            resolve_lambda_form_argument(&boxed, &[], true)?,
            Value::Int(_)
        ));
    }

    // Exercise interpret_lambda_form with IDENTITY, ZERO, negative result, and OOB result.
    let int_class = thread
        .class("java/lang/Integer")
        .await?
        .static_value("TYPE")?;
    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            std::slice::from_ref(&int_class),
        )
        .await?;
    let id_form = id_mh.as_object_ref()?.value("form")?;
    assert_eq!(
        interpret_lambda_form(thread.clone(), &id_form, vec![id_mh, Value::Int(123)]).await?,
        Value::Int(123)
    );

    let zero_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "zero(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[int_class],
        )
        .await?;
    let zero_form = zero_mh.as_object_ref()?.value("form")?;
    assert_eq!(
        interpret_lambda_form(thread.clone(), &zero_form, vec![zero_mh.clone()]).await?,
        Value::Int(0)
    );

    // Pad missing args & test out-of-bounds result index.
    zero_form
        .as_object_mut()?
        .set_value("result", Value::Int(999))?;
    assert!(
        interpret_lambda_form(thread.clone(), &zero_form, Vec::new())
            .await
            .is_err()
    );
    zero_form
        .as_object_mut()?
        .set_value("result", Value::Int(-1))?;
    assert_eq!(
        interpret_lambda_form(thread, &zero_form, vec![zero_mh]).await?,
        Value::Object(None)
    );
    Ok(())
}

#[tokio::test]
async fn test_member_name_param_is_primitive_field_and_method_variants() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let int_cls = thread.class("int").await?.to_object(&thread).await?;
    let str_cls = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    assert!(!is_primitive_class_mirror(&Value::Int(1)));
    assert!(is_primitive_class_mirror(&int_cls));
    assert!(!is_primitive_class_mirror(&str_cls));
    assert_eq!(method_type_param_is_primitive(&str_cls), None);

    let member_cls = thread.class("java/lang/invoke/MemberName").await?;
    let make_member = |flags: i32, ty: Value| -> Result<Value> {
        let mut o = Object::new(member_cls.clone())?;
        o.set_value("flags", Value::Int(flags))?;
        o.set_value("type", ty)?;
        Ok(Value::new_object(gc, Reference::Object(o)))
    };

    // Field reference kinds: GetStatic, PutStatic, GetField, PutField, unknown.
    let field_flag = |rk: ReferenceKind| {
        MemberNameFlags::IS_FIELD.bits()
            | (i32::from(rk.kind()) << MemberNameFlags::REFERENCE_KIND_SHIFT.bits())
    };
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            field_flag(ReferenceKind::GetStatic),
            int_cls.clone()
        )?),
        Some(Vec::new())
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            field_flag(ReferenceKind::PutStatic),
            "I".to_object(&thread).await?
        )?),
        Some(vec![true])
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            field_flag(ReferenceKind::GetField),
            str_cls.clone()
        )?),
        Some(vec![false])
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            field_flag(ReferenceKind::PutField),
            int_cls.clone()
        )?),
        Some(vec![false, true])
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            MemberNameFlags::IS_FIELD.bits(),
            int_cls.clone()
        )?),
        None
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(
            field_flag(ReferenceKind::PutStatic),
            Value::Object(None)
        )?),
        None
    );
    Ok(())
}

#[tokio::test]
async fn test_member_name_param_is_primitive_methods() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let int_cls = thread.class("int").await?.to_object(&thread).await?;
    let str_cls = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let void_cls = thread.class("void").await?.to_object(&thread).await?;
    let member_cls = thread.class("java/lang/invoke/MemberName").await?;
    let make_member = |flags: i32, ty: Value| -> Result<Value> {
        let mut o = Object::new(member_cls.clone())?;
        o.set_value("flags", Value::Int(flags))?;
        o.set_value("type", ty)?;
        Ok(Value::new_object(gc, Reference::Object(o)))
    };

    // Method type encodings: String descriptor, Object[]{rtype, Class[]}, Class[]{rtype, p0}, empty, unknown.
    let static_flags = i32::from(MethodAccessFlags::STATIC.bits())
        | (i32::from(ReferenceKind::InvokeStatic.kind())
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits());
    let str_desc = "(ILjava/lang/String;)V".to_object(&thread).await?;
    assert_eq!(
        member_name_param_is_primitive(&make_member(static_flags, str_desc)?),
        Some(vec![true, false])
    );

    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
    let ptypes_arr = Value::new_object(
        gc,
        Reference::try_from((cls_arr_cls.clone(), vec![int_cls.clone(), str_cls.clone()]))?,
    );
    let nested_type = Value::new_object(
        gc,
        Reference::try_from((obj_arr_cls.clone(), vec![void_cls.clone(), ptypes_arr]))?,
    );
    let inst_flags = i32::from(ReferenceKind::InvokeVirtual.kind())
        << MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    assert_eq!(
        member_name_param_is_primitive(&make_member(inst_flags, nested_type)?),
        Some(vec![false, true, false])
    );

    let flat_type = Value::new_object(
        gc,
        Reference::try_from((cls_arr_cls, vec![void_cls, int_cls]))?,
    );
    let ctor_flags = MemberNameFlags::IS_CONSTRUCTOR.bits()
        | (i32::from(ReferenceKind::NewInvokeSpecial.kind())
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits());
    assert_eq!(
        member_name_param_is_primitive(&make_member(ctor_flags, flat_type)?),
        Some(vec![true])
    );

    let empty_arr = Value::new_object(gc, Reference::try_from((obj_arr_cls, Vec::<Value>::new()))?);
    assert_eq!(
        member_name_param_is_primitive(&make_member(static_flags, empty_arr)?),
        None
    );
    assert_eq!(
        member_name_param_is_primitive(&make_member(static_flags, Value::Object(None))?),
        None
    );
    Ok(())
}

#[tokio::test]
async fn test_named_function_param_is_primitive_and_basic_types() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let bt_cls = thread
        .class("java/lang/invoke/LambdaForm$BasicType")
        .await?;
    assert!(is_primitive_basic_type(&Value::Int(1)));
    assert!(!is_primitive_basic_type(&Value::Int(0)));
    assert!(is_primitive_basic_type(&bt_cls.static_value("I_TYPE")?));
    assert!(!is_primitive_basic_type(&bt_cls.static_value("L_TYPE")?));
    let text = "not-bt".to_object(&thread).await?;
    assert!(!is_primitive_basic_type(&text));

    // IDENTITY intrinsic fallback & None fallback.
    let i_type = bt_cls.static_value("I_TYPE")?;
    assert_eq!(
        named_function_param_is_primitive(
            &Value::Object(None),
            &Value::Object(None),
            None,
            Some("IDENTITY"),
            Some(&i_type),
        ),
        Some(vec![true])
    );
    assert_eq!(
        named_function_param_is_primitive(
            &Value::Object(None),
            &Value::Object(None),
            None,
            None,
            None,
        ),
        None
    );

    // resolvedHandle.type fallback.
    let int_type = thread
        .class("java/lang/Integer")
        .await?
        .static_value("TYPE")?;
    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[int_type],
        )
        .await?;
    assert_eq!(
        named_function_param_is_primitive(
            &Value::Object(None),
            &Value::Object(None),
            Some(&id_mh),
            None,
            None,
        ),
        Some(vec![true])
    );

    // resolve_lambda_form_argument preserves boxed wrappers when expects_primitive is false.
    let boxed = thread
        .object("java/lang/Integer", "I", &[Value::Int(42)])
        .await?;
    assert_eq!(resolve_lambda_form_argument(&boxed, &[], false)?, boxed);
    assert_eq!(
        resolve_lambda_form_argument(&boxed, &[], true)?,
        Value::Int(42)
    );
    Ok(())
}

#[tokio::test]
async fn test_resolve_member_name_descriptor_variants() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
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
    let cls_arr = thread.class("[Ljava/lang/Class;").await?;
    let obj_arr = thread.class("[Ljava/lang/Object;").await?;

    // String type
    let desc_str = "(I)V".to_object(&thread).await?;
    assert_eq!(
        dispatch::resolve_member_name_descriptor(&thread, Some(&desc_str), None).await?,
        "(I)V"
    );

    // Nested Object[] `[rtype, Class[] ptypes]`
    let ptypes = Value::new_object(
        gc,
        Reference::try_from((cls_arr, vec![int_mirror.clone(), str_mirror.clone()]))?,
    );
    let nested = Value::new_object(
        gc,
        Reference::try_from((obj_arr.clone(), vec![obj_mirror.clone(), ptypes]))?,
    );
    assert_eq!(
        dispatch::resolve_member_name_descriptor(&thread, Some(&nested), None).await?,
        "(ILjava/lang/String;)Ljava/lang/Object;"
    );

    // Flat Object[] `[rtype, p0, p1]`
    let flat = Value::new_object(
        gc,
        Reference::try_from((obj_arr, vec![int_mirror, str_mirror, obj_mirror]))?,
    );
    assert_eq!(
        dispatch::resolve_member_name_descriptor(&thread, Some(&flat), None).await?,
        "(Ljava/lang/String;Ljava/lang/Object;)I"
    );

    // Unknown type class with fallback descriptor vs error
    let unknown = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    assert_eq!(
        dispatch::resolve_member_name_descriptor(&thread, Some(&unknown), Some(&desc_str)).await?,
        "(I)V"
    );
    assert!(
        dispatch::resolve_member_name_descriptor(&thread, Some(&unknown), None)
            .await
            .is_err()
    );

    // None type with fallback descriptor vs missing both error
    assert_eq!(
        dispatch::resolve_member_name_descriptor(&thread, None, Some(&desc_str)).await?,
        "(I)V"
    );
    assert!(
        dispatch::resolve_member_name_descriptor(&thread, None, None)
            .await
            .is_err()
    );

    Ok(())
}

#[tokio::test]
async fn test_call_method_handle_target_interpret_threshold_and_field_cast() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // 1. Trigger `LambdaForm$LFI.interpret_*` warm-up counter and `compileToBytecode` at 256.
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            std::slice::from_ref(&int_mirror),
        )
        .await?;
    let form = id_mh.as_object_ref()?.value("form")?;
    let lfi_cls = thread.class("java/lang/invoke/LambdaForm$Holder").await?;
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let lfi_mirror = lfi_cls.to_object(&thread).await?;
    let mut mn_obj = Object::new(mn_cls.clone())?;
    mn_obj.set_value("clazz", lfi_mirror)?;
    mn_obj.set_value("name", "interpret_I".to_object(&thread).await?)?;
    mn_obj.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_METHOD.bits()
                | (i32::from(ReferenceKind::InvokeStatic.kind())
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()),
        ),
    )?;
    let lfi_member = Value::new_object(gc, Reference::Object(mn_obj));

    // Set `isCompiled = false` and `invocationCounter = 254` to exercise both cold increment
    // and compilation trigger on the next call.
    {
        let mut form_mut = form.as_object_mut()?;
        let _ = form_mut.set_value("isCompiled", Value::Int(0));
        let _ = form_mut.set_value("invocationCounter", Value::Int(254));
    }
    let r1 = call_method_handle_target(
        Arc::clone(&thread),
        &lfi_member,
        vec![id_mh.clone(), Value::Int(12)],
    )
    .await?;
    assert_eq!(r1, Value::Int(12));
    let r2 = call_method_handle_target(
        Arc::clone(&thread),
        &lfi_member,
        vec![id_mh.clone(), Value::Int(34)],
    )
    .await?;
    assert_eq!(r2, Value::Int(34));
    let r3 = call_method_handle_target(
        Arc::clone(&thread),
        &lfi_member,
        vec![id_mh, Value::Int(56)],
    )
    .await?;
    assert_eq!(r3, Value::Int(56));

    // 2. GetField on a mismatched receiver triggers ClassCastException.
    let lookup_cls = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?;
    let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
    let int_cls_mirror = thread
        .class("java/lang/Integer")
        .await?
        .to_object(&thread)
        .await?;
    let getter_mh = thread
        .try_invoke(
            lookup_cls.name(),
            "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[
                impl_lookup,
                int_cls_mirror,
                "value".to_object(&thread).await?,
                int_mirror,
            ],
        )
        .await?;
    let getter_member = getter_mh.as_object_ref()?.value("member")?;
    let wrong_receiver = "not-an-integer".to_object(&thread).await?;
    let cast_err =
        call_method_handle_target(Arc::clone(&thread), &getter_member, vec![wrong_receiver]).await;
    assert!(
        cast_err.is_err(),
        "GetField with mismatched receiver class must fail with ClassCastException"
    );

    Ok(())
}

#[tokio::test]
async fn test_invoke_handle_errors_call_site_and_link_to_empty() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Empty parameters for invoke and all linkTo* variants
    assert!(invoke(thread.clone(), Parameters::default()).await.is_err());
    assert!(
        link_to_interface(thread.clone(), Parameters::default())
            .await
            .is_err()
    );
    assert!(
        link_to_native(thread.clone(), Parameters::default())
            .await
            .is_err()
    );
    assert!(
        link_to_special(thread.clone(), Parameters::default())
            .await
            .is_err()
    );
    assert!(
        link_to_static(thread.clone(), Parameters::default())
            .await
            .is_err()
    );
    assert!(
        link_to_virtual(thread.clone(), Parameters::default())
            .await
            .is_err()
    );

    // call_site_type mismatch: invokeExact -> WrongMethodTypeException; invoke -> asType adaptation
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let id_int = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[int_mirror],
        )
        .await?;
    let obj_mirror = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let obj_to_obj = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            &[obj_mirror.clone(), obj_mirror],
        )
        .await?;
    let boxed_7 = thread
        .object("java/lang/Integer", "I", &[Value::Int(7)])
        .await?;

    let mut exact_params = Parameters::new(vec![id_int.clone(), boxed_7.clone()]);
    exact_params.set_call_site_type(obj_to_obj.clone());
    assert!(matches!(
        invoke_exact(thread.clone(), exact_params).await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::WrongMethodTypeException(_)
        ))
    ));

    let mut adapt_params = Parameters::new(vec![id_int, boxed_7]);
    adapt_params.set_call_site_type(obj_to_obj);
    let adapted = invoke(thread.clone(), adapt_params)
        .await?
        .expect("boxed int");
    assert_eq!(adapted.as_i32()?, 7);

    // MethodHandle with neither vmentry nor member -> error
    let plain_obj = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    assert!(
        invoke(thread.clone(), Parameters::new(vec![plain_obj]))
            .await
            .is_err()
    );

    // link_to_native with invalid jdk/internal/foreign/abi/NativeEntryPoint handle -> error
    if let Ok(nep_cls) = thread
        .class("jdk/internal/foreign/abi/NativeEntryPoint")
        .await
    {
        let mut nep = Object::new(nep_cls)?;
        nep.set_value("downcallStubAddress", Value::Long(999_999))?;
        let nep_val = Value::new_object(gc, Reference::Object(nep));
        assert!(
            link_to_native(thread, Parameters::new(vec![nep_val]))
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_invoke_handle_direct_ctor() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let lookup = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?
        .static_value("IMPL_LOOKUP")?;
    let sb_cls = thread
        .class("java/lang/StringBuilder")
        .await?
        .to_object(&thread)
        .await?;
    let void_mt = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["()V".to_object(&thread).await?, Value::Object(None)],
        )
        .await?;
    let ctor_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup.clone(), sb_cls, void_mt],
        )
        .await?;
    // DirectMethodHandle$Constructor fast path
    let built = invoke_exact(thread.clone(), Parameters::new(vec![ctor_mh.clone()]))
        .await?
        .expect("sb");
    assert_eq!(
        built.as_object_ref()?.class().name(),
        "java/lang/StringBuilder"
    );

    // Constructor with abstract instanceClass falls back to LambdaForm vmentry (which errors cleanly)
    let number_cls = thread
        .class("java/lang/Number")
        .await?
        .to_object(&thread)
        .await?;
    ctor_mh
        .as_object_mut()?
        .set_value("instanceClass", number_cls)?;
    assert!(
        invoke_exact(thread.clone(), Parameters::new(vec![ctor_mh.clone()]))
            .await
            .is_err()
    );

    // DirectMethodHandle$Constructor with null initMethod skips direct_ctor
    ctor_mh
        .as_object_mut()?
        .set_value("initMethod", Value::Object(None))?;
    assert!(
        invoke_exact(thread, Parameters::new(vec![ctor_mh]))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_invoke_handle_special_and_accessors() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let lookup = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?
        .static_value("IMPL_LOOKUP")?;

    // DirectMethodHandle$Special fast path (non-interface caller)
    let str_cls = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let len_mt = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["()I".to_object(&thread).await?, Value::Object(None)],
        )
        .await?;
    let special_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[lookup.clone(), str_cls.clone(), "length".to_object(&thread).await?, len_mt, str_cls],
        )
        .await?;
    let hi = "hello".to_object(&thread).await?;
    let len = invoke_exact(thread.clone(), Parameters::new(vec![special_mh, hi]))
        .await?
        .expect("len");
    assert_eq!(len.as_i32()?, 5);

    // DirectMethodHandle$Accessor & StaticAccessor fast paths
    let simple_cls = thread.class("Simple").await?.to_object(&thread).await?;
    let int_type = thread.class("int").await?.to_object(&thread).await?;
    let getter = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[lookup.clone(), simple_cls.clone(), "publicValue".to_object(&thread).await?, int_type.clone()],
        )
        .await?;
    let static_getter = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, simple_cls, "ANSWER".to_object(&thread).await?, int_type],
        )
        .await?;
    let simple_inst = thread.object("Simple", "", &[] as &[Value]).await?;
    let _ = invoke_exact(thread.clone(), Parameters::new(vec![getter, simple_inst])).await?;
    let _ = invoke_exact(thread, Parameters::new(vec![static_getter])).await?;
    Ok(())
}

#[tokio::test]
async fn test_lambda_form_interpret_edge_cases() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let lf_cls = thread.class("java/lang/invoke/LambdaForm").await?;
    let name_cls = thread.class("java/lang/invoke/LambdaForm$Name").await?;
    let nf_cls = thread
        .class("java/lang/invoke/LambdaForm$NamedFunction")
        .await?;
    let bt_cls = thread
        .class("java/lang/invoke/LambdaForm$BasicType")
        .await?;
    let name_arr_cls = thread.class("[Ljava/lang/invoke/LambdaForm$Name;").await?;
    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let int_cls = thread.class("int").await?.to_object(&thread).await?;

    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[int_cls],
        )
        .await?;

    // Helper: make a LambdaForm$Name with given function, type, args
    let make_name = |func: Value, ty: Value, args: Vec<Value>| -> Result<Value> {
        let mut n = Object::new(name_cls.clone())?;
        n.set_value("function", func)?;
        n.set_value("type", ty)?;
        n.set_value(
            "arguments",
            Value::new_object(gc, Reference::try_from((obj_arr_cls.clone(), args))?),
        )?;
        Ok(Value::new_object(gc, Reference::Object(n)))
    };

    // 1. NamedFunction with resolvedHandle (member=null), L_TYPE output boxes primitive int, boxed arg unboxed!
    let mut nf_resolved = Object::new(nf_cls.clone())?;
    nf_resolved.set_value("resolvedHandle", id_mh.clone())?;
    let nf_resolved = Value::new_object(gc, Reference::Object(nf_resolved));
    let boxed_arg = thread
        .object("java/lang/Integer", "I", &[Value::Int(88)])
        .await?;
    let n_box = make_name(nf_resolved, bt_cls.static_value("L_TYPE")?, vec![boxed_arg])?;

    let mut form = Object::new(lf_cls.clone())?;
    form.set_value("arity", Value::Int(1))?;
    form.set_value("result", Value::Int(2))?;
    form.set_value(
        "names",
        Value::new_object(
            gc,
            Reference::try_from((
                name_arr_cls.clone(),
                vec![Value::Object(None), Value::Object(None), n_box],
            ))?,
        ),
    )?;
    let form_val = Value::new_object(gc, Reference::Object(form));
    // Extra input args (> arity) trigger `if i >= arity { break; }` and null name slot triggers continue!
    let boxed_res = interpret_lambda_form(
        thread.clone(),
        &form_val,
        vec![Value::Int(1), Value::Int(2)],
    )
    .await?;
    assert_eq!(boxed_res.as_i32()?, 88);

    // 2. NamedFunction with neither member nor resolvedHandle -> error
    let nf_empty = Value::new_object(gc, Reference::Object(Object::new(nf_cls.clone())?));
    let n_err = make_name(nf_empty, Value::Object(None), Vec::new())?;
    let mut form_err = Object::new(lf_cls)?;
    form_err.set_value("arity", Value::Int(0))?;
    form_err.set_value("result", Value::Int(0))?;
    form_err.set_value(
        "names",
        Value::new_object(gc, Reference::try_from((name_arr_cls, vec![n_err]))?),
    )?;
    assert!(
        interpret_lambda_form(
            thread,
            &Value::new_object(gc, Reference::Object(form_err)),
            Vec::new()
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_lambda_form_intrinsics_and_param_type_fallbacks() -> Result<()> {
    let (vm11, thread11) = crate::test::java11_thread().await?;
    let gc11 = vm11.garbage_collector();
    let lf_cls = thread11.class("java/lang/invoke/LambdaForm").await?;
    let name_cls = thread11.class("java/lang/invoke/LambdaForm$Name").await?;
    let nf_cls = thread11
        .class("java/lang/invoke/LambdaForm$NamedFunction")
        .await?;
    let name_arr_cls = thread11
        .class("[Ljava/lang/invoke/LambdaForm$Name;")
        .await?;
    let obj_arr_cls = thread11.class("[Ljava/lang/Object;").await?;
    let intr_cls = thread11
        .class("java/lang/invoke/MethodHandleImpl$Intrinsic")
        .await?;

    // On Java 11, NamedFunction carries `intrinsicName`; test IDENTITY (0 args) & ZERO (null type)
    if nf_cls.declared_field("intrinsicName").is_ok() {
        for intr_name in ["IDENTITY", "ZERO"] {
            let mut nf = Object::new(nf_cls.clone())?;
            nf.set_value("intrinsicName", intr_cls.static_value(intr_name)?)?;
            let mut n = Object::new(name_cls.clone())?;
            n.set_value("function", Value::new_object(gc11, Reference::Object(nf)))?;
            n.set_value(
                "arguments",
                Value::new_object(
                    gc11,
                    Reference::try_from((obj_arr_cls.clone(), Vec::<Value>::new()))?,
                ),
            )?;
            let mut f = Object::new(lf_cls.clone())?;
            f.set_value("arity", Value::Int(0))?;
            f.set_value("result", Value::Int(0))?;
            f.set_value(
                "names",
                Value::new_object(
                    gc11,
                    Reference::try_from((
                        name_arr_cls.clone(),
                        vec![Value::new_object(gc11, Reference::Object(n))],
                    ))?,
                ),
            )?;
            let out = interpret_lambda_form(
                thread11.clone(),
                &Value::new_object(gc11, Reference::Object(f)),
                Vec::new(),
            )
            .await?;
            assert!(out.is_null());
        }
    }

    // method_type_param_is_primitive with null ptypes, named_function_param_is_primitive with function.type and member
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let prim_int_cls = thread.class("int").await?.to_object(&thread).await?;
    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[prim_int_cls],
        )
        .await?;
    let empty_mt = Value::new_object(
        gc,
        Reference::Object(Object::new(
            thread.class("java/lang/invoke/MethodType").await?,
        )?),
    );
    assert_eq!(method_type_param_is_primitive(&empty_mt), Some(Vec::new()));
    let mut nf_typed = Object::new(
        thread
            .class("java/lang/invoke/LambdaForm$NamedFunction")
            .await?,
    )?;
    nf_typed.set_value("type", id_mh.as_object_ref()?.value("type")?)?;
    assert_eq!(
        named_function_param_is_primitive(
            &Value::new_object(gc, Reference::Object(nf_typed)),
            &Value::Object(None),
            None,
            None,
            None
        ),
        Some(vec![true])
    );
    let member = create_test_member_name(
        &thread,
        "java/lang/Integer",
        "valueOf",
        "(I)Ljava/lang/Integer;",
        ReferenceKind::InvokeStatic,
    )
    .await?;
    assert_eq!(
        named_function_param_is_primitive(&Value::Object(None), &member, None, None, None),
        Some(vec![false, true])
    );
    Ok(())
}

#[tokio::test]
async fn test_dispatch_extra_branches() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // method_type_descriptor_sync when methodDescriptor is null, plus fallback when rtype is null
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let mt = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            &[int_mirror.clone(), int_mirror],
        )
        .await?;
    mt.as_object_mut()?
        .set_value("methodDescriptor", Value::Object(None))?;
    assert_eq!(
        dispatch::method_type_descriptor(&thread, &mt).await?,
        "(I)I"
    );

    let empty_mt = Value::new_object(
        gc,
        Reference::Object(Object::new(
            thread.class("java/lang/invoke/MethodType").await?,
        )?),
    );
    assert!(
        dispatch::method_type_descriptor(&thread, &empty_mt)
            .await
            .is_err()
    );

    // holder_class with missing descriptor falls back to dispatch_holder_method
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let holder_mirror = thread
        .class("java/lang/invoke/DirectMethodHandle$Holder")
        .await?
        .to_object(&thread)
        .await?;
    let mut holder_mn = Object::new(mn_cls)?;
    holder_mn.set_value("clazz", holder_mirror)?;
    holder_mn.set_value("name", "constant_L".to_object(&thread).await?)?;
    holder_mn.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_METHOD.bits()
                | (i32::from(ReferenceKind::InvokeStatic.kind())
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()),
        ),
    )?;
    assert_eq!(
        call_method_handle_target(
            thread.clone(),
            &Value::new_object(gc, Reference::Object(holder_mn)),
            vec![Value::Int(91)]
        )
        .await?,
        Value::Int(91)
    );

    // InvokeSpecial <init> with empty args allocates and initializes Object
    let init_mn = create_test_member_name(
        &thread,
        "java/lang/Object",
        "<init>",
        "()V",
        ReferenceKind::InvokeSpecial,
    )
    .await?;
    let new_obj = call_method_handle_target(thread, &init_mn, Vec::new()).await?;
    assert_eq!(new_obj.as_object_ref()?.class().name(), "java/lang/Object");
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_holder_extra_branches_and_bmh_fallback() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let lookup = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?
        .static_value("IMPL_LOOKUP")?;
    let sb_cls = thread
        .class("java/lang/StringBuilder")
        .await?
        .to_object(&thread)
        .await?;
    let void_mt = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["()V".to_object(&thread).await?, Value::Object(None)],
        )
        .await?;
    let ctor_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup.clone(), sb_cls, void_mt],
        )
        .await?;
    assert!(direct_constructor_instance_class(&ctor_mh)?.is_some());
    assert!(method_handle_return_class(&ctor_mh)?.is_some());

    // constant_L on a constant-carrier BMH vs non-constant-carrier BMH
    let str_cls = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let const_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
            &[str_cls.clone(), "constVal".to_object(&thread).await?],
        )
        .await?;
    assert_eq!(
        dispatch_holder_method(thread.clone(), "constant_L", vec![const_mh])
            .await?
            .as_string()?,
        "constVal"
    );

    let int_val_of_mt = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
            &["(Ljava/lang/String;)Ljava/lang/Integer;".to_object(&thread).await?, Value::Object(None)],
        )
        .await?;
    let val_of = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[lookup, thread.class("java/lang/Integer").await?.to_object(&thread).await?, "valueOf".to_object(&thread).await?, int_val_of_mt],
        )
        .await?;
    let bound_args = Value::new_object(
        gc,
        Reference::try_from((
            thread.class("[Ljava/lang/Object;").await?,
            vec!["123".to_object(&thread).await?],
        ))?,
    );
    let bmh = thread
        .try_invoke("java/lang/invoke/MethodHandles", "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;", &[val_of, Value::Int(0), bound_args])
        .await?;
    // Non-constant-carrier BMH returned as-is by constant_L
    assert_eq!(
        dispatch_holder_method(thread.clone(), "constant_L", vec![bmh.clone()]).await?,
        bmh
    );
    // Clear BMH form to exercise extract_target_and_bound_args dispatch fallback
    bmh.as_object_mut()?
        .set_value("form", Value::Object(None))?;
    assert_eq!(
        dispatch_holder_method(thread.clone(), "invokeStatic", vec![bmh])
            .await?
            .as_i32()?,
        123
    );

    // newInvokeSpecial with member.type = null ("()V" fallback) & with member = null (form path)
    let ctor_member = ctor_mh.as_object_ref()?.value("member")?;
    ctor_member
        .as_object_mut()?
        .set_value("type", Value::Object(None))?;
    assert_eq!(
        dispatch_holder_method(thread.clone(), "newInvokeSpecial", vec![ctor_mh.clone()])
            .await?
            .as_object_ref()?
            .class()
            .name(),
        "java/lang/StringBuilder"
    );
    ctor_mh
        .as_object_mut()?
        .set_value("member", Value::Object(None))?;
    let _ = dispatch_holder_method(thread.clone(), "newInvokeSpecial", vec![ctor_mh]).await;

    // extract_target_and_bound_args fallback to form.vmentry when no member & not BMH
    let handle_cls = thread.class("java/lang/invoke/MethodHandle").await?;
    let id_str = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[str_cls],
        )
        .await?;
    let (vmentry, bound) = extract_target_and_bound_args(&id_str, &handle_cls, 0, 10)?;
    assert!(!vmentry.is_null());
    assert_eq!(bound, [] as [Value; 0]);
    Ok(())
}

#[tokio::test]
async fn test_java8_interpret_compile_to_bytecode() -> Result<()> {
    let (vm, thread) = crate::test::java8_thread().await?;
    let gc = vm.garbage_collector();
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let id_mh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[int_mirror],
        )
        .await?;
    let form = id_mh.as_object_ref()?.value("form")?;
    {
        let mut form_mut = form.as_object_mut()?;
        let _ = form_mut.set_value("isCompiled", Value::Int(0));
        let _ = form_mut.set_value("invocationCounter", Value::Int(255));
    }
    let lfi_cls = thread.class("java/lang/invoke/LambdaForm").await?;
    let mn_cls = thread.class("java/lang/invoke/MemberName").await?;
    let mut mn = Object::new(mn_cls)?;
    mn.set_value("clazz", lfi_cls.to_object(&thread).await?)?;
    mn.set_value("name", "interpret_I".to_object(&thread).await?)?;
    mn.set_value(
        "flags",
        Value::Int(
            MemberNameFlags::IS_METHOD.bits()
                | (i32::from(ReferenceKind::InvokeStatic.kind())
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()),
        ),
    )?;
    // On Java 8, LambdaForm$LFI class triggers `compileToBytecode()Ljava/lang/invoke/MemberName;`
    let lfi_mirror = thread
        .class("java/lang/invoke/LambdaForm$BasicType")
        .await?
        .to_object(&thread)
        .await?;
    mn.set_value("clazz", lfi_mirror)?;
    let res = call_method_handle_target(
        thread,
        &Value::new_object(gc, Reference::Object(mn)),
        vec![id_mh, Value::Int(77)],
    )
    .await?;
    assert_eq!(res, Value::Int(77));
    Ok(())
}
