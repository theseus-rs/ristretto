//! The same JDWP metadata and array queries run against the reference JVM and Ristretto.

use ristretto_jdb::{Error, JdwpClient, Result, Tag, TaggedValue, TypeTag, UntaggedValue};

fn type_id(client: &JdwpClient, signature: &str) -> Result<u64> {
    let classes = client.vm_classes_by_signature(signature)?;
    classes
        .first()
        .map(|class| class.type_id)
        .ok_or_else(|| Error::NotFound(signature.to_string()))
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
pub fn check_metadata(client: &JdwpClient) -> Result<()> {
    let string = type_id(client, "Ljava/lang/String;")?;
    let object = type_id(client, "Ljava/lang/Object;")?;
    assert_eq!(client.class_superclass(string)?, object);
    assert_eq!(client.ref_type_class_loader(string)?, 0);
    assert_eq!(client.ref_type_modifiers(string)? & 0x11, 0x11); // public final
    assert!(client.ref_type_status(string)?.is_prepared());
    assert_eq!(client.ref_type_source_file(string)?, "String.java");
    let (signature, generic) = client.ref_type_signature_with_generic(string)?;
    assert_eq!(signature, "Ljava/lang/String;");
    assert!(generic.contains("Ljava/lang/Comparable<Ljava/lang/String;>;"));
    assert!(
        client
            .ref_type_interfaces(string)?
            .contains(&type_id(client, "Ljava/lang/CharSequence;")?)
    );
    let (major, minor) = client.ref_type_class_file_version(string)?;
    assert!(major >= 53);
    assert_eq!(minor, 0);
    let pool = client.ref_type_constant_pool(string)?;
    assert!(pool.count > 1);
    assert!(pool.bytes.windows(7).any(|chunk| chunk == b"isEmpty"));
    let mirror = client.ref_type_class_object(string)?;
    assert_eq!(
        client.class_object_reflected_type(mirror)?,
        (TypeTag::Class, string)
    );
    assert!(
        client
            .ref_type_fields(string)?
            .iter()
            .any(|field| field.name == "value" && field.signature == "[B")
    );
    let methods = client.ref_type_methods(string)?;
    let method = methods
        .iter()
        .find(|m| m.name == "isEmpty" && m.signature == "()Z")
        .ok_or_else(|| Error::NotFound("String.isEmpty()Z".into()))?;
    assert!(!client.method_is_obsolete(string, method.method_id)?);
    let code = client.method_bytecodes(string, method.method_id)?;
    assert_eq!(code.last(), Some(&0xac)); // ireturn
    let module = client.ref_type_module(string)?;
    assert_eq!(client.module_name(module)?, "java.base");
    assert_eq!(client.module_class_loader(module)?, 0);
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
pub fn check_array_updates(client: &JdwpClient) -> Result<()> {
    let array = client.array_type_new_instance(type_id(client, "[I")?, 4)?;
    assert_eq!(array.tag, Tag::Array);
    client.object_disable_collection(array.object_id)?;
    assert!(!client.object_is_collected(array.object_id)?);
    assert_eq!(client.array_length(array.object_id)?, 4);
    client.array_set_values(
        array.object_id,
        1,
        &[UntaggedValue::Int(-5), UntaggedValue::Int(42)],
    )?;
    assert_eq!(
        client.array_get_values(array.object_id, 0, 4)?,
        [
            TaggedValue::Int(0),
            TaggedValue::Int(-5),
            TaggedValue::Int(42),
            TaggedValue::Int(0)
        ]
    );
    client.object_enable_collection(array.object_id)?;
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts wire replies from both debugger targets"
)]
pub fn check_suspended_invocations(session: &mut ristretto_jdb::DebugSession) -> Result<()> {
    use ristretto_jdb::InvokeOptions;

    let thread = session
        .current_thread()
        .ok_or_else(|| Error::NotFound("event thread".into()))?;
    let TaggedValue::Object(receiver) = session.eval("this")? else {
        return Err(Error::NotFound("breakpoint receiver".into()));
    };
    let client = session.client();
    let class = type_id(client, "LRistrettoJdbTarget;")?;
    let worker = type_id(client, "LRistrettoJdbTarget$Calculation;")?;
    let lock = client.object_monitor_info(receiver)?;
    assert_eq!(lock.owner, thread);
    assert_eq!(lock.entry_count, 1);
    assert!(
        client
            .thread_owned_monitors(thread)?
            .iter()
            .any(|lock| lock.object_id == receiver)
    );
    assert!(
        client
            .thread_owned_monitors_stack_depth_info(thread)?
            .iter()
            .any(|entry| entry.monitor.object_id == receiver && entry.stack_depth == 0)
    );
    assert_eq!(
        client.thread_current_contended_monitor(thread)?.object_id,
        0
    );

    let ctor = client
        .ref_type_methods(class)?
        .into_iter()
        .find(|m| m.name == "<init>" && m.signature == "(I)V")
        .ok_or_else(|| Error::NotFound("counter constructor".into()))?;
    let options = InvokeOptions::SINGLE_THREADED;
    let created = client.class_new_instance(
        class,
        thread,
        ctor.method_id,
        &[TaggedValue::Int(7)],
        options,
    )?;
    assert_eq!(created.exception.object_id, 0);
    let object = created.new_object.object_id;
    assert_eq!(
        client.object_reference_type(object)?,
        (TypeTag::Class, class)
    );
    let counter = client
        .ref_type_fields(class)?
        .into_iter()
        .find(|field| field.name == "counter")
        .ok_or_else(|| Error::NotFound("counter field".into()))?;
    assert_eq!(
        client.object_get_values(object, &[counter.field_id])?,
        [TaggedValue::Int(7)]
    );
    client.object_set_values(object, &[(counter.field_id, UntaggedValue::Int(35))])?;
    assert_eq!(
        client.object_get_values(object, &[counter.field_id])?,
        [TaggedValue::Int(35)]
    );
    let failed = client.class_new_instance(
        class,
        thread,
        ctor.method_id,
        &[TaggedValue::Int(-1)],
        options,
    )?;
    assert_eq!(failed.new_object.object_id, 0);
    assert_eq!(
        client.object_reference_type(failed.exception.object_id)?.1,
        type_id(client, "Ljava/lang/IllegalArgumentException;")?
    );

    let multiply = client
        .ref_type_methods(worker)?
        .into_iter()
        .find(|m| m.name == "multiply")
        .ok_or_else(|| Error::NotFound("Calculation.multiply".into()))?;
    let vars = client.method_variable_table(worker, multiply.method_id)?;
    assert_eq!(vars.arg_cnt, 3);
    assert!(
        vars.slots
            .iter()
            .any(|slot| slot.name == "y" && slot.slot == 2)
    );
    let result = client.interface_invoke_method(
        worker,
        thread,
        multiply.method_id,
        &[TaggedValue::Long(-6), TaggedValue::Int(7)],
        options,
    )?;
    assert_eq!(result.return_value, TaggedValue::Long(-42));
    assert_eq!(result.exception.object_id, 0);
    Ok(())
}
