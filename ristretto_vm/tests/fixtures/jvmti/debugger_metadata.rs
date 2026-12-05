//! The same JDWP metadata and array queries run against the reference JVM and Ristretto.

use ristretto_jdb::{Error, JdwpClient, Result, Tag, TaggedValue, TypeTag, UntaggedValue};

const FORCED_RESULT: i64 = 0x1_0000_0001;

pub fn force_return_before_method_body(session: &mut ristretto_jdb::DebugSession) -> Result<()> {
    session.set_breakpoint_in_method("RistrettoJdbTarget", "debuggerReturn", Some(Vec::new()))?;
    session.cont()?;
    session.wait_for_stop(Some(std::time::Duration::from_secs(15)))?;
    let thread = session
        .current_thread()
        .ok_or_else(|| Error::NotFound("breakpoint thread".into()))?;
    session
        .client()
        .thread_force_early_return(thread, &TaggedValue::Long(FORCED_RESULT))
}

fn type_id(client: &JdwpClient, signature: &str) -> Result<u64> {
    let classes = client.vm_classes_by_signature(signature)?;
    classes
        .first()
        .map(|class| class.type_id)
        .ok_or_else(|| Error::NotFound(signature.to_string()))
}

fn method_id(client: &JdwpClient, class: u64, name: &str) -> Result<u64> {
    client
        .ref_type_methods(class)?
        .into_iter()
        .find(|method| method.name == name)
        .map(|method| method.method_id)
        .ok_or_else(|| Error::NotFound(name.to_owned()))
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "compares method tables on both debugger targets"
)]
fn check_method_tables(client: &JdwpClient) -> Result<()> {
    use ristretto_jdb::ErrorCode::{AbsentInformation, NativeMethod};
    let target = type_id(client, "LRistrettoJdbTarget;")?;
    let native = method_id(client, target, "debuggerNative")?;
    assert!(matches!(
        client.method_line_table(target, native),
        Err(Error::Jdwp(NativeMethod))
    ));
    assert!(matches!(
        client.method_variable_table(target, native),
        Err(Error::Jdwp(NativeMethod))
    ));
    assert_eq!(client.method_bytecodes(target, native)?, [0u8; 0]);

    let interface = type_id(client, "LRistrettoJdbTarget$Calculation;")?;
    let abstract_method = method_id(client, interface, "apply")?;
    let lines = client.method_line_table(interface, abstract_method)?;
    assert_eq!((lines.start, lines.end), (-1, -1));
    assert_eq!(lines.lines, []);
    for variables in [
        client.method_variable_table(interface, abstract_method)?,
        client.method_variable_table_with_generic(interface, abstract_method)?,
    ] {
        assert_eq!(variables.arg_cnt, 5); // receiver, long and double
        assert_eq!(variables.slots, []);
    }
    assert_eq!(
        client.method_bytecodes(interface, abstract_method)?,
        [0u8; 0]
    );

    let stripped = type_id(client, "LNoDebugInfo;")?;
    let twice = method_id(client, stripped, "twice")?;
    assert!(matches!(
        client.method_variable_table(stripped, twice),
        Err(Error::Jdwp(AbsentInformation))
    ));
    for (class, method, debug_info) in [
        (target, method_id(client, target, "compute")?, true),
        (stripped, twice, false),
    ] {
        let code = client.method_bytecodes(class, method)?;
        let lines = client.method_line_table(class, method)?;
        assert_eq!(lines.start, 0);
        assert_eq!(usize::try_from(lines.end + 1).ok(), Some(code.len()));
        assert_eq!(!lines.lines.is_empty(), debug_info);
    }
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
pub fn check_metadata(client: &JdwpClient) -> Result<()> {
    check_method_tables(client)?;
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
    // A debugger can enumerate the loaded types with either packet format,
    // then use the returned ID in a separate reference type request.
    for (classes, expected_generic) in [
        (client.vm_all_classes()?, ""),
        (client.vm_all_classes_with_generic()?, generic.as_str()),
    ] {
        let entry = classes
            .iter()
            .find(|info| info.type_id == string)
            .ok_or_else(|| Error::NotFound("enumerated String type".into()))?;
        assert_eq!(entry.signature, signature);
        assert_eq!(entry.generic_signature, expected_generic);
        assert_eq!(entry.ref_type_tag, TypeTag::Class);
        assert!(entry.status.is_prepared());
    }
    let module = client.ref_type_module(string)?;
    assert!(client.vm_all_modules()?.contains(&module));
    assert_eq!(client.module_name(module)?, "java.base");
    assert_eq!(client.module_class_loader(module)?, 0);
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
pub fn check_array_updates(client: &JdwpClient) -> Result<()> {
    use TaggedValue as T;
    use UntaggedValue as U;

    let text = client.vm_create_string("array element")?;
    let other_text = client.vm_create_string("another element")?;
    for (signature, default, first, second) in [
        ("[Z", U::Boolean(false), T::Boolean(true), T::Boolean(false)),
        ("[B", U::Byte(0), T::Byte(i8::MIN), T::Byte(i8::MAX)),
        ("[C", U::Char(0), T::Char(0xd83e), T::Char(0xdd80)),
        ("[S", U::Short(0), T::Short(i16::MIN), T::Short(i16::MAX)),
        ("[I", U::Int(0), T::Int(-5), T::Int(42)),
        ("[J", U::Long(0), T::Long(i64::MIN), T::Long(i64::MAX)),
        ("[F", U::Float(0.0), T::Float(-1.25), T::Float(2.5)),
        ("[D", U::Double(0.0), T::Double(-0.125), T::Double(1.25)),
        (
            "[Ljava/lang/String;",
            U::Object(0),
            T::String(text),
            T::String(other_text),
        ),
    ] {
        let array = client.array_type_new_instance(type_id(client, signature)?, 4)?;
        let id = array.object_id;
        assert_eq!(array.tag, Tag::Array);
        client.object_disable_collection(id)?;
        assert!(!client.object_is_collected(id)?);
        assert_eq!(client.array_length(id)?, 4);
        client.array_set_values(id, 1, &[first.to_untagged(), second.to_untagged()])?;
        let values = client.array_get_values(id, 0, 4)?;
        let [left, stored_first, stored_second, right] = values.as_slice() else {
            return Err(Error::NotFound(format!("four elements of {signature}")));
        };
        assert_eq!(
            (stored_first, stored_second),
            (&first, &second),
            "{signature}"
        );
        assert_eq!(left.to_untagged(), default);
        assert_eq!(right.to_untagged(), default);
        client.object_enable_collection(id)?;
    }
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
fn check_suspended_frames(client: &JdwpClient, thread: u64) -> Result<()> {
    use ristretto_jdb::ErrorCode::{InvalidIndex, InvalidLength};

    let count = client.thread_frame_count(thread)?;
    let all = client.thread_frames(thread, 0, -1)?;
    assert!(count >= 2);
    assert_eq!(usize::try_from(count).ok(), Some(all.len()));
    assert_eq!(
        Some(client.thread_frames(thread, 0, 1)?.as_slice()),
        all.get(..1)
    );
    assert_eq!(
        Some(client.thread_frames(thread, 1, -1)?.as_slice()),
        all.get(1..)
    );
    assert_eq!(client.thread_frames(thread, 0, 0)?, []);

    let initial_suspends = client.thread_suspend_count(thread)?;
    client.thread_suspend(thread)?;
    assert_eq!(client.thread_suspend_count(thread)?, initial_suspends + 1);
    client.thread_resume(thread)?;
    assert_eq!(client.thread_suspend_count(thread)?, initial_suspends);
    assert_eq!(client.thread_frames(thread, 0, -1)?, all);

    assert_eq!(client.thread_frames(thread, count, -1)?, []);
    assert_eq!(client.thread_frames(thread, -1, 0)?, []);
    for (start, length, expected) in [
        (-1, 1, InvalidIndex),
        (0, -2, InvalidLength),
        (count, 1, InvalidIndex),
        (0, count + 1, InvalidLength),
    ] {
        assert!(matches!(client.thread_frames(thread, start, length),
                         Err(Error::Jdwp(actual)) if actual == expected));
    }
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
fn check_loader_and_thread_group(
    client: &JdwpClient,
    class: u64,
    worker: u64,
    thread: u64,
) -> Result<()> {
    let loader = client.ref_type_class_loader(class)?;
    assert_ne!(loader, 0);
    let visible = client.class_loader_visible_classes(loader)?;
    assert!(
        visible
            .iter()
            .any(|ty| ty.ref_type_tag == TypeTag::Class && ty.type_id == class)
    );
    assert!(
        visible
            .iter()
            .any(|ty| ty.ref_type_tag == TypeTag::Interface && ty.type_id == worker)
    );
    let group = client.thread_group(thread)?;
    assert!(
        client
            .thread_group_children(group)?
            .child_threads
            .contains(&thread)
    );
    assert_ne!(client.thread_group_name(group)?, "");
    let mut ancestor = group;
    let mut visited = std::collections::HashSet::new();
    loop {
        assert!(visited.insert(ancestor), "cyclic thread group hierarchy");
        let parent = client.thread_group_parent(ancestor)?;
        if parent == 0 {
            assert!(client.vm_top_level_thread_groups()?.contains(&ancestor));
            break;
        }
        assert!(
            client
                .thread_group_children(parent)?
                .child_groups
                .contains(&ancestor)
        );
        ancestor = parent;
    }

    let paths = client.vm_class_paths()?;
    assert!(std::path::Path::new(&paths.base_dir).is_absolute());
    assert!(paths.classpaths.iter().any(|path| {
        std::path::Path::new(path)
            .join("RistrettoJdbTarget.class")
            .is_file()
    }));
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
fn check_mixed_field_packet(client: &JdwpClient, class: u64, thread: u64) -> Result<()> {
    use TaggedValue as T;

    let text = client.vm_create_string("field value")?;
    let values = [
        ("flag", T::Boolean(true)),
        ("octet", T::Byte(-125)),
        ("letter", T::Char(0x2603)),
        ("small", T::Short(-30_000)),
        ("whole", T::Int(-1_234_567)),
        ("wide", T::Long(i64::MAX)),
        ("single", T::Float(-3.25)),
        ("precise", T::Double(0.125)),
        ("message", T::String(text)),
    ];
    let fields = client.ref_type_fields(class)?;
    let mut updates = Vec::new();
    let mut field_ids = Vec::new();
    let mut expected = Vec::new();
    for (name, value) in values {
        let field = fields
            .iter()
            .find(|field| field.name == name)
            .ok_or_else(|| Error::NotFound(name.to_string()))?;
        updates.push((field.field_id, value.to_untagged()));
        field_ids.push(field.field_id);
        expected.push(value);
    }
    // Sending these fields in one packet checks the wire width of every value.
    client.class_set_values(class, &updates)?;
    assert_eq!(client.ref_type_get_values(class, &field_ids)?, expected);
    let describe = client
        .ref_type_methods(class)?
        .into_iter()
        .find(|method| method.name == "describeFields")
        .ok_or_else(|| Error::NotFound("describeFields".into()))?;
    let result = client.class_invoke_method(
        class,
        thread,
        describe.method_id,
        &[],
        ristretto_jdb::InvokeOptions::SINGLE_THREADED,
    )?;
    assert_eq!(result.exception.object_id, 0);
    let T::String(id) = result.return_value else {
        return Err(Error::NotFound("described field values".into()));
    };
    assert_eq!(
        client.string_value(id)?,
        "true:-125:9731:-30000:-1234567:9223372036854775807:-3.25:0.125:field value"
    );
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
    check_suspended_frames(client, thread)?;
    check_loader_and_thread_group(client, class, worker, thread)?;
    check_mixed_field_packet(client, class, thread)?;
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

#[expect(
    clippy::panic_in_result_fn,
    reason = "shared assertions for both debugger targets"
)]
pub fn check_expressions(session: &mut ristretto_jdb::DebugSession) -> Result<()> {
    assert_eq!(
        session.eval("forcedResult")?,
        TaggedValue::Long(FORCED_RESULT)
    );
    assert_eq!(session.eval("reachedReturn")?, TaggedValue::Boolean(false));
    assert_eq!(session.eval("compute(2, 5)")?, TaggedValue::Int(17));
    assert_eq!(session.eval("twice(9)")?, TaggedValue::Int(18));
    assert_eq!(
        session.eval("new RistrettoJdbTarget(73).counter")?,
        TaggedValue::Int(73)
    );
    let previous = session.eval("this.counter")?;
    assert_eq!(
        session.set_expression("counter = 38")?,
        TaggedValue::Int(38)
    );
    assert_eq!(session.eval("this.counter")?, TaggedValue::Int(38));
    let TaggedValue::Int(counter) = previous else {
        return Err(Error::Evaluation("expected integer counter".into()));
    };
    session.set_expression(&format!("this.counter = {counter}"))?;
    for (expression, diagnostic) in [
        ("new RistrettoJdbTarget(-1)", "IllegalArgumentException"),
        ("new RistrettoJdbTarget(1, 2, 3)", "constructor"),
        ("scores[0].field", "primitive"),
        ("a.compute()", "primitive"),
        ("this.absentField", "not found"),
        ("this.absentMethod()", "not found"),
    ] {
        let Err(error) = session.eval(expression) else {
            return Err(Error::Evaluation(format!("expected {expression} to fail")));
        };
        assert!(
            error.to_string().contains(diagnostic),
            "{expression}: {error}"
        );
    }
    for assignment in [
        "scores[1] = this",
        "this.counter = this",
        "sum[0] = 1",
        "this.absentField = 1",
    ] {
        assert!(session.set_expression(assignment).is_err(), "{assignment}");
    }
    assert_eq!(session.eval("this.counter")?, previous);
    assert_eq!(session.eval("scores[1]")?, TaggedValue::Int(20));
    Ok(())
}
