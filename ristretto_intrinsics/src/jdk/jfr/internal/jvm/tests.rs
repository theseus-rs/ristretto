use super::*;
use crate::jdk::jfr::internal::state::TICKS_PER_SECOND;
use ristretto_types::{JavaObject, Parameters, VM};

#[tokio::test]
async fn test_lifecycle_and_clocks() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    assert_eq!(
        Some(Value::from(true)),
        is_available(thread.clone(), Parameters::default())?
    );
    assert_eq!(
        Some(Value::from(true)),
        is_product(thread.clone(), Parameters::default())?
    );
    assert_eq!(
        Some(Value::from(true)),
        get_allowed_to_do_event_retransforms(thread.clone(), Parameters::default())?
    );

    // createJFR(true) simulates failure via IllegalStateException
    let err = create_jfr(thread.clone(), Parameters::new(vec![Value::from(true)]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Unable to start JFR"));

    assert_eq!(
        Some(Value::from(true)),
        create_jfr(thread.clone(), Parameters::new(vec![Value::from(false)])).await?
    );
    assert_eq!(
        Some(Value::from(false)),
        is_recording(thread.clone(), Parameters::default())?
    );

    begin_recording(thread.clone(), Parameters::default())?;
    assert_eq!(
        Some(Value::from(true)),
        is_recording(thread.clone(), Parameters::default())?
    );
    end_recording(thread.clone(), Parameters::default())?;
    assert_eq!(
        Some(Value::from(false)),
        is_recording(thread.clone(), Parameters::default())?
    );

    let t1 = counter_time(thread.clone(), Parameters::default())?
        .unwrap()
        .as_i64()?;
    let t2 = counter_time(thread.clone(), Parameters::default())?
        .unwrap()
        .as_i64()?;
    assert!(t1 >= 1 && t2 >= t1);
    assert_eq!(
        Some(Value::Long(TICKS_PER_SECOND)),
        get_ticks_frequency(thread.clone(), Parameters::default())?
    );
    assert_eq!(
        Some(Value::Double(1.0)),
        get_time_conversion_factor(thread.clone(), Parameters::default())?
    );
    assert!(
        nanos_now(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?
            > 0
    );

    assert_eq!(
        Some(Value::from(true)),
        destroy_jfr(thread, Parameters::default())?
    );
    Ok(())
}

#[tokio::test]
async fn test_type_ids_and_string_constants() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let str_name = "java.lang.String".to_object(&thread).await?;
    let id = get_type_id_0(thread.clone(), Parameters::new(vec![str_name]))?
        .unwrap()
        .as_i64()?;
    assert_eq!(id, 321);

    let custom = "custom.UnknownType".to_object(&thread).await?;
    let custom_id = get_type_id_0(thread.clone(), Parameters::new(vec![custom.clone()]))?
        .unwrap()
        .as_i64()?;
    assert!((330..500).contains(&custom_id));
    assert_eq!(
        custom_id,
        get_type_id_0(thread.clone(), Parameters::new(vec![custom]))?
            .unwrap()
            .as_i64()?
    );

    let hello = "hello jfr".to_object(&thread).await?;
    assert_eq!(
        Some(Value::from(true)),
        add_string_constant(thread.clone(), Parameters::new(vec![Value::Long(7), hello]))?
    );
    assert_eq!(
        Some(Value::from(false)),
        add_string_constant(
            thread.clone(),
            Parameters::new(vec![Value::Long(8), Value::Object(None)])
        )?
    );

    let obj_class = thread.class("java/lang/Object").await?;
    let obj_mirror = obj_class.to_object(&thread).await?;
    let cid = get_class_id(thread.clone(), Parameters::new(vec![obj_mirror.clone()]))
        .await?
        .unwrap()
        .as_i64()?;
    assert!(cid >= 501);
    let tid = get_type_id_1(thread, Parameters::new(vec![obj_mirror]))
        .await?
        .unwrap()
        .as_i64()?;
    assert_eq!(cid, tid);
    Ok(())
}

#[tokio::test]
async fn test_java_8_epoch_and_string_constant() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    assert_eq!(
        Some(Value::from(false)),
        should_log(thread.clone(), Parameters::new(vec![Value::Int(1)]))?
    );
    let epoch_addr = get_epoch_address(thread.clone(), Parameters::default())?
        .unwrap()
        .as_i64()?;
    assert!(epoch_addr != 0);
    assert_eq!(
        epoch_addr,
        get_epoch_address(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?
    );
    let s = "jfr8".to_object(&thread).await?;
    assert_eq!(
        Some(Value::from(true)),
        add_string_constant_java_8(
            thread,
            Parameters::new(vec![Value::from(false), Value::Long(1), s])
        )?
    );
    Ok(())
}

#[tokio::test]
async fn test_settings_validation_and_filters() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    set_stack_depth(thread.clone(), Parameters::new(vec![Value::Int(128)]))?;
    assert!(set_stack_depth(thread.clone(), Parameters::new(vec![Value::Int(0)])).is_err());
    assert!(
        set_global_buffer_count(thread.clone(), Parameters::new(vec![Value::Long(1)])).is_err()
    );
    set_global_buffer_count(thread.clone(), Parameters::new(vec![Value::Long(4)]))?;
    set_global_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(65_536)]))?;
    set_memory_size(
        thread.clone(),
        Parameters::new(vec![Value::Long(1_048_576)]),
    )?;
    set_thread_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(8192)]))?;
    set_enabled(
        thread.clone(),
        Parameters::new(vec![Value::Long(100), Value::from(true)]),
    )?;
    set_stack_trace_enabled(
        thread.clone(),
        Parameters::new(vec![Value::Long(100), Value::from(true)]),
    )?;
    assert_eq!(
        Some(Value::from(true)),
        set_threshold(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(10)])
        )?
    );
    assert_eq!(
        Some(Value::from(true)),
        set_cutoff(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(20)])
        )?
    );
    assert_eq!(
        Some(Value::from(true)),
        set_throttle(
            thread.clone(),
            Parameters::new(vec![Value::Long(100), Value::Long(5), Value::Long(1000)])
        )?
    );
    set_miscellaneous(
        thread.clone(),
        Parameters::new(vec![Value::Long(100), Value::Long(1)]),
    )?;
    set_method_sampling_period(
        thread.clone(),
        Parameters::new(vec![Value::Long(100), Value::Long(20)]),
    )?;
    set_cpu_period(thread.clone(), Parameters::new(vec![Value::Long(10_000)]))?;
    set_cpu_rate(thread.clone(), Parameters::new(vec![Value::Double(50.0)]))?;

    let filter_id = register_stack_filter(
        thread.clone(),
        Parameters::new(vec![Value::Object(None), Value::Object(None)]),
    )?
    .unwrap()
    .as_i64()?;
    assert!(filter_id >= 1);
    unregister_stack_filter(
        thread.clone(),
        Parameters::new(vec![Value::Long(filter_id)]),
    )?;

    let dump = "/tmp/jfr_dump".to_object(&thread).await?;
    set_dump_path(thread.clone(), Parameters::new(vec![dump]))?;
    let got = get_dump_path(thread.clone(), Parameters::default())
        .await?
        .unwrap()
        .as_string()?;
    assert_eq!(got, "/tmp/jfr_dump");

    let pid = get_pid(thread.clone(), Parameters::default())
        .await?
        .unwrap()
        .as_string()?;
    assert_ne!(pid, "");

    assert!(
        host_total_memory(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?
            >= 0
    );
    assert!(
        host_total_swap_memory(thread.clone(), Parameters::default())?
            .unwrap()
            .as_i64()?
            >= 0
    );
    let _ = is_containerized(thread.clone(), Parameters::default()).await?;
    let _ = drain_stale_method_tracer_ids(thread.clone(), Parameters::default())?;
    let _ = set_method_trace_filters(
        thread,
        Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
        ]),
    )?;
    Ok(())
}

#[tokio::test]
async fn test_java_17_method_sampling_interval_and_handler() -> Result<()> {
    let (_vm, thread) = crate::test::java17_thread().await?;
    set_method_sampling_interval(
        thread.clone(),
        Parameters::new(vec![Value::Long(100), Value::Long(20)]),
    )?;
    set_sample_threads(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
    assert_eq!(
        Some(Value::Object(None)),
        get_handler(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?
    );
    assert_eq!(
        Some(Value::from(false)),
        set_handler(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)])
        )
        .await?
    );
    Ok(())
}

#[tokio::test]
async fn test_abort_throws_internal_error() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let msg = "disk full".to_object(&thread).await.expect("string");
    let err = abort(thread, Parameters::new(vec![msg])).unwrap_err();
    assert!(err.to_string().contains("disk full"));
}

#[tokio::test]
async fn flushing_writers_preserves_committed_and_unfinished_events() -> Result<()> {
    // Initializing the JDK's EventWriter can start a Java thread on WASI.
    tokio::task::LocalSet::new()
        .run_until(check_event_writers())
        .await
}

async fn check_event_writers() -> Result<()> {
    for version in [
        ristretto_classloader::JAVA_17_VERSION,
        ristretto_classloader::JAVA_25_VERSION,
    ] {
        let (vm, _) = crate::test::version_thread(version).await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("primordial thread")
            .thread
            .clone();
        begin_recording(thread.clone(), Parameters::default())?;
        let legacy = version == ristretto_classloader::JAVA_17_VERSION;
        let writer = if legacy {
            new_event_writer_0(thread.clone(), Parameters::default()).await?
        } else {
            new_event_writer_1(thread.clone(), Parameters::default()).await?
        }
        .expect("writer");
        let field = |name| -> Result<i64> { Ok(writer.as_object_ref()?.value(name)?.as_i64()?) };
        let base = field("startPosition")?;
        let capacity = field("maxPosition")? - base;
        let memory = vm.native_memory();
        memory.write_bytes(base, b"abcdefgh");
        writer
            .as_object_mut()?
            .set_value("startPosition", Value::Long(base + 3))?;
        let args =
            |requested| Parameters::new(vec![writer.clone(), Value::Int(5), Value::Int(requested)]);
        let requested = i32::try_from(capacity)?;
        if legacy {
            assert_eq!(
                flush_1(thread.clone(), args(requested))?,
                Some(Value::from(false))
            );
        } else {
            assert_eq!(flush_2(thread.clone(), args(requested))?, None);
        }
        let new_base = field("startPosition")?;
        assert_ne!(new_base, base);
        assert_eq!(field("currentPosition")?, new_base + 5);
        assert!(field("maxPosition")? - new_base >= capacity + 5);
        assert_eq!(memory.read_bytes(new_base, 5), b"defgh");
        let state = jfr_state(&thread)?;
        assert_eq!(state.lock()?.chunk.pending_events, b"abc");
        if legacy {
            let slot = field("startPositionAddress")?;
            assert_eq!(memory.read_i64(slot), Some(new_base));
        } else {
            let params = || Parameters::new(vec![Value::Long(new_base + 5)]);
            assert_eq!(
                commit(thread.clone(), params())?,
                Some(Value::Long(new_base + 5))
            );
            assert_eq!(
                commit(thread.clone(), params())?,
                Some(Value::Long(new_base + 5))
            );
            assert_eq!(state.lock()?.chunk.pending_events, b"abcdefgh");
            flush_2(thread.clone(), args(i32::MAX))?;
            assert!(!writer.as_object_ref()?.value("valid")?.as_bool()?);
            assert_eq!(state.lock()?.chunk.pending_events, b"abcdefgh");
        }
        mark_chunk_final(thread.clone(), Parameters::default())?;
        assert!(state.lock()?.final_chunk);
        destroy_jfr(thread, Parameters::default())?;
    }
    Ok(())
}

fn make_synthetic_event_class(
    name: &str,
    super_name: &str,
    is_event_class: bool,
    is_excluded: bool,
    with_config_field: bool,
) -> Result<Arc<ristretto_classloader::Class>> {
    use ristretto_classfile::{ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType};
    let mut pool = ConstantPool::new();
    let this_class = pool.add_class(name)?;
    let super_class = pool.add_class(super_name)?;
    let mut fields = Vec::new();
    if with_config_field {
        let name_index = pool.add_utf8("eventConfiguration")?;
        let descriptor_index = pool.add_utf8("Ljava/lang/Object;")?;
        fields.push(Field {
            access_flags: FieldAccessFlags::PRIVATE
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::SYNTHETIC,
            name_index,
            descriptor_index,
            field_type: FieldType::parse("Ljava/lang/Object;")?,
            attributes: Vec::new(),
        });
    }
    let class = ristretto_classloader::Class::from(
        None,
        ClassFile {
            constant_pool: pool,
            this_class,
            super_class,
            fields,
            ..Default::default()
        },
    )?;
    class.apply_jfr_preparation(&ristretto_classloader::jfr::JfrPreparation {
        is_event_hierarchy: true,
        is_event_class,
        is_excluded,
        retransform_base_bytes: None,
    });
    Ok(class)
}

#[tokio::test]
async fn test_get_all_event_classes_filters_uninitialized_failed_and_excluded() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    let uninit =
        make_synthetic_event_class("test/UninitEvent", "jdk/jfr/Event", true, false, true)?;
    let being_init =
        make_synthetic_event_class("test/BeingInitEvent", "jdk/jfr/Event", true, false, true)?;
    being_init.begin_initialization(1)?;
    let failed =
        make_synthetic_event_class("test/FailedEvent", "jdk/jfr/Event", true, false, true)?;
    failed.begin_initialization(1)?;
    failed.fail_initialization("boom".to_string())?;
    let excluded =
        make_synthetic_event_class("test/ExcludedEvent", "jdk/jfr/Event", true, true, false)?;
    excluded.begin_initialization(1)?;
    excluded.complete_initialization()?;
    let ready = make_synthetic_event_class("test/ReadyEvent", "jdk/jfr/Event", true, false, true)?;
    ready.begin_initialization(1)?;
    ready.complete_initialization()?;

    {
        let state = jfr_state(&thread)?;
        let mut inner = state.lock()?;
        for cls in [&uninit, &being_init, &failed, &excluded, &ready] {
            inner.track_event_class(cls);
        }
    }

    let list = get_all_event_classes(thread.clone(), Parameters::default())
        .await?
        .expect("ArrayList");
    let size = thread
        .try_invoke(
            "java/util/ArrayList",
            "size()I",
            std::slice::from_ref(&list),
        )
        .await?
        .as_i32()?;
    let mut names = Vec::new();
    for i in 0..size {
        let elem = thread
            .try_invoke(
                "java/util/ArrayList",
                "get(I)Ljava/lang/Object;",
                &[list.clone(), Value::Int(i)],
            )
            .await?;
        let name = thread
            .try_invoke("java/lang/Class", "getName()Ljava/lang/String;", &[elem])
            .await?
            .as_string()?;
        names.push(name);
    }

    assert!(names.iter().any(|n| n == "test.ReadyEvent"));
    assert!(!names.iter().any(|n| n == "test.UninitEvent"));
    assert!(!names.iter().any(|n| n == "test.BeingInitEvent"));
    assert!(!names.iter().any(|n| n == "test.FailedEvent"));
    assert!(!names.iter().any(|n| n == "test.ExcludedEvent"));
    Ok(())
}

#[tokio::test]
async fn test_configuration_does_not_leak_or_clobber_parent_event_class() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    let parent =
        make_synthetic_event_class("test/ParentEventCfg", "jdk/jfr/Event", true, false, true)?;
    parent.begin_initialization(1)?;
    parent.complete_initialization()?;

    let child = make_synthetic_event_class(
        "test/ExcludedChildCfg",
        "test/ParentEventCfg",
        true,
        true,
        false,
    )?;
    child.set_parent(Some(parent.clone()))?;
    child.begin_initialization(1)?;
    child.complete_initialization()?;

    let parent_mirror = parent.to_object(&thread).await?;
    let child_mirror = child.to_object(&thread).await?;
    let sentinel = "parent-config-sentinel".to_object(&thread).await?;
    let other = "child-clobber-attempt".to_object(&thread).await?;

    assert_eq!(
        Some(Value::from(true)),
        set_configuration(
            thread.clone(),
            Parameters::new(vec![parent_mirror.clone(), sentinel.clone()])
        )
        .await?
    );
    assert_eq!(
        Some(Value::from(false)),
        set_configuration(
            thread.clone(),
            Parameters::new(vec![child_mirror.clone(), other])
        )
        .await?
    );
    let child_cfg = get_configuration(thread.clone(), Parameters::new(vec![child_mirror]))
        .await?
        .expect("child config value");
    assert!(
        child_cfg.is_null(),
        "excluded child must not inherit parent eventConfiguration"
    );

    let parent_cfg = get_configuration(thread, Parameters::new(vec![parent_mirror]))
        .await?
        .expect("parent config value");
    assert_eq!(parent_cfg.as_string()?, "parent-config-sentinel");
    Ok(())
}

#[tokio::test]
async fn test_jvm_helper_edge_cases() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mut inner = JfrInner::default();

    // read_java_thread_tid: null & non-object
    assert_eq!(read_java_thread_tid(&Value::Object(None)), 0);
    assert_eq!(read_java_thread_tid(&Value::Int(5)), 0);

    // read_java_thread_name: non-object, object without name, object with null name, Java 8 char[] name
    assert_eq!(read_java_thread_name(&Value::Int(5)), "");
    let plain_obj = thread.object("java/lang/Object", "", &[]).await?;
    assert_eq!(read_java_thread_name(&plain_obj), "");
    let tg_null = thread
        .object(
            "java/lang/ThreadGroup",
            "Ljava/lang/String;",
            &[Value::Object(None)],
        )
        .await?;
    assert_eq!(read_java_thread_name(&tg_null), "");

    // is_virtual_java_thread: non-object & ordinary object
    assert!(!is_virtual_java_thread(&Value::Int(5)));
    assert!(!is_virtual_java_thread(&plain_obj));

    // intern_thread_group_recursive: depth limit, null, non-object
    assert_eq!(
        intern_thread_group_recursive(&mut inner, &Value::Object(None), 0),
        0
    );
    assert_eq!(intern_thread_group_recursive(&mut inner, &plain_obj, 16), 0);
    assert_eq!(
        intern_thread_group_recursive(&mut inner, &Value::Int(5), 0),
        0
    );

    // register_java_thread: null, non-object, object without group/holder
    assert_eq!(register_java_thread(&mut inner, &Value::Object(None), 1), 0);
    assert_eq!(register_java_thread(&mut inner, &Value::Int(5), 9), 9);
    assert_eq!(register_java_thread(&mut inner, &plain_obj, 11), 11);

    // read_string_array with null element & read_int_array non-null
    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let s1 = "abc".to_object(&thread).await?;
    let str_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((str_arr_cls, vec![Value::Object(None), s1]))?,
    );
    assert_eq!(
        read_string_array(&str_arr)?,
        vec![String::new(), "abc".to_string()]
    );
    let int_arr = Value::new_object(gc, ristretto_classloader::Reference::from(vec![1i32, 2, 3]));
    assert_eq!(read_int_array(&int_arr)?, vec![1, 2, 3]);
    Ok(())
}

#[tokio::test]
async fn test_java_8_thread_char_array_name_and_destroy_epoch() -> Result<()> {
    let (_vm, thread) = crate::test::java8_thread().await?;
    let java_thread = thread.java_object().await;
    assert_ne!(read_java_thread_name(&java_thread), "");

    // addStringConstant(Java 8) with null string returns false
    assert_eq!(
        add_string_constant_java_8(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                Value::Long(9),
                Value::Object(None)
            ])
        )?,
        Some(Value::from(false))
    );
    // getEpochAddress + destroyJFR frees epoch_address
    let addr = get_epoch_address(thread.clone(), Parameters::default())?
        .expect("epoch")
        .as_i64()?;
    assert_ne!(addr, 0);
    assert_eq!(
        destroy_jfr(thread, Parameters::default())?,
        Some(Value::from(true))
    );
    Ok(())
}

#[tokio::test]
async fn test_settings_errors_and_filters_populated() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    set_compressed_integers(thread.clone(), Parameters::new(vec![Value::from(false)]))?;
    set_force_instrumentation(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
    set_file_notification(thread.clone(), Parameters::new(vec![Value::Long(1024)]))?;
    assert!(
        set_global_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(100)])).is_err()
    );
    assert!(set_memory_size(thread.clone(), Parameters::new(vec![Value::Long(100)])).is_err());
    assert!(
        set_thread_buffer_size(thread.clone(), Parameters::new(vec![Value::Long(100)])).is_err()
    );

    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let cls_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr_cls.clone(),
            vec!["java.lang.String".to_object(&thread).await?],
        ))?,
    );
    let m_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr_cls.clone(),
            vec!["length".to_object(&thread).await?],
        ))?,
    );
    let a_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr_cls,
            vec!["java.lang.Override".to_object(&thread).await?],
        ))?,
    );
    let mod_arr = Value::new_object(gc, ristretto_classloader::Reference::from(vec![1i32]));
    let ids = set_method_trace_filters(
        thread.clone(),
        Parameters::new(vec![cls_arr, m_arr, a_arr, mod_arr]),
    )?;
    assert!(ids.is_some());
    assert_eq!(jfr_state(&thread)?.lock()?.method_trace_filters.len(), 1);
    Ok(())
}

#[tokio::test]
async fn test_lifecycle_output_rotation_data_loss_and_logging() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let dir = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
    let p1 = dir.path().join("c1.jfr").to_string_lossy().into_owned();
    let p2 = dir.path().join("c2.jfr").to_string_lossy().into_owned();
    let p3 = dir.path().join("c3.jfr").to_string_lossy().into_owned();

    // abort(null)
    assert!(abort(thread.clone(), Parameters::new(vec![Value::Object(None)])).is_err());

    // registerNatives, setDumpPath(null), setRepositoryLocation(Some/None), storeMetadataDescriptor(None)
    register_natives(thread.clone(), Parameters::default())?;
    set_dump_path(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    let repo = dir.path().to_string_lossy().to_object(&thread).await?;
    set_repository_location(thread.clone(), Parameters::new(vec![repo]))?;
    set_repository_location(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    store_metadata_descriptor(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    let raw_meta = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i8; 4]));
    store_metadata_descriptor(thread.clone(), Parameters::new(vec![raw_meta]))?;

    // Output rotation: idle -> open p1 -> beginRecording -> rotate to p2 -> flush_0 -> endRecording
    set_output(
        thread.clone(),
        Parameters::new(vec![p1.to_object(&thread).await?]),
    )?;
    begin_recording(thread.clone(), Parameters::default())?;
    set_output(
        thread.clone(),
        Parameters::new(vec![p2.to_object(&thread).await?]),
    )?;
    flush_0(thread.clone(), Parameters::default())?;
    let _ = get_chunk_start_nanos(thread.clone(), Parameters::default())?;

    // emitDataLoss when jdk.DataLoss is enabled
    {
        let state = jfr_state(&thread)?;
        let mut inner = state.lock()?;
        inner.metadata_schema.types_by_name.insert(
            "jdk.DataLoss".to_string(),
            crate::jdk::jfr::internal::metadata::TypeSchema {
                id: 88,
                name: "jdk.DataLoss".to_string(),
                super_type: None,
                fields: vec![],
            },
        );
        inner.event_settings.entry(88).or_default().enabled = true;
    }
    emit_data_loss(thread.clone(), Parameters::new(vec![Value::Long(512)]))?;
    set_file_notification(thread.clone(), Parameters::new(vec![Value::Long(1)]))?;
    assert_eq!(
        should_rotate_disk(thread.clone(), Parameters::default())?,
        Some(Value::from(true))
    );
    end_recording(thread.clone(), Parameters::default())?;

    // In-memory recording dumped to disk (else if inner.recording branch in set_output)
    begin_recording(thread.clone(), Parameters::default())?;
    set_output(
        thread.clone(),
        Parameters::new(vec![p3.to_object(&thread).await?]),
    )?;
    set_output(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    end_recording(thread.clone(), Parameters::default())?;

    // log, logEvent, subscribeLogLevel, uncaughtException
    for lvl in 1..=5 {
        let msg = "m".to_object(&thread).await?;
        log(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(lvl), msg]),
        )?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let lines = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((
                str_arr_cls,
                vec!["l".to_object(&thread).await?],
            ))?,
        );
        log_event(
            thread.clone(),
            Parameters::new(vec![Value::Int(lvl), lines, Value::from(false)]),
        )?;
    }
    subscribe_log_level(
        thread.clone(),
        Parameters::new(vec![Value::Object(None), Value::Int(0)]),
    )?;
    let th = thread.java_object().await;
    let ex = thread.object("java/lang/RuntimeException", "", &[]).await?;
    uncaught_exception(thread, Parameters::new(vec![th, ex]))?;
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_events_intrinsics_and_retransform_edges() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    assert_eq!(
        emit_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(1), Value::Long(2), Value::Long(3)])
        )?,
        Some(Value::from(false))
    );
    assert_eq!(
        emit_old_object_samples_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(true)])
        )?,
        None
    );
    assert_eq!(
        emit_old_object_samples_1(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(true), Value::from(false)])
        )?,
        None
    );
    assert_eq!(
        get_class_id(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
        Some(Value::Long(0))
    );
    assert_eq!(
        get_class_id_non_intrinsic(thread.clone(), Parameters::new(vec![Value::Object(None)]))
            .await?,
        Some(Value::Long(0))
    );
    assert_eq!(
        get_configuration(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
        Some(Value::Object(None))
    );
    assert_eq!(
        set_configuration(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Object(None)])
        )
        .await?,
        Some(Value::from(false))
    );
    assert_eq!(
        get_type_id_0(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
        Some(Value::Long(0))
    );
    assert_eq!(
        is_excluded_1(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
        Some(Value::from(false))
    );
    assert_eq!(
        is_instrumented(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
        Some(Value::from(false))
    );
    let _ = get_unloaded_event_class_count(thread.clone(), Parameters::default())?;

    let str_mirror = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    assert_eq!(
        is_excluded_1(thread.clone(), Parameters::new(vec![str_mirror.clone()])).await?,
        Some(Value::from(false))
    );
    assert_eq!(
        is_instrumented(thread.clone(), Parameters::new(vec![str_mirror.clone()])).await?,
        Some(Value::from(false))
    );

    // retransformClasses: null, empty array, and non-event class (exercises JVMUpcalls path)
    retransform_classes(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?;
    let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
    let empty_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((cls_arr_cls.clone(), vec![]))?,
    );
    retransform_classes(thread.clone(), Parameters::new(vec![empty_arr])).await?;
    let one_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((cls_arr_cls, vec![str_mirror]))?,
    );
    retransform_classes(thread, Parameters::new(vec![one_arr])).await?;

    // Java 17 getHandler / setHandler / getEventWriter / retransformClasses (!use_v21_sig)
    let (vm17, thread17) = crate::test::java17_thread().await?;
    let gc17 = vm17.garbage_collector();
    let obj_m17 = thread17
        .class("java/lang/Object")
        .await?
        .to_object(&thread17)
        .await?;
    assert_eq!(
        get_handler(thread17.clone(), Parameters::new(vec![obj_m17.clone()])).await?,
        Some(Value::Object(None))
    );
    assert_eq!(
        set_handler(
            thread17.clone(),
            Parameters::new(vec![obj_m17.clone(), Value::Object(None)])
        )
        .await?,
        Some(Value::from(false))
    );
    assert_eq!(
        get_event_writer_0(thread17.clone(), Parameters::default())?,
        Some(Value::Object(None))
    );
    let cls_arr17 = thread17.class("[Ljava/lang/Class;").await?;
    let one_arr17 = Value::new_object(
        gc17,
        ristretto_classloader::Reference::try_from((cls_arr17, vec![obj_m17]))?,
    );
    retransform_classes(thread17, Parameters::new(vec![one_arr17])).await?;
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_stack_and_threads_exclude_include_and_filters() -> Result<()> {
    let (vm, thread) = crate::test::java21_thread().await?;
    let gc = vm.garbage_collector();
    let java_thread = thread.java_object().await;

    // getThreadId with null and valid thread
    assert_eq!(
        get_thread_id(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
        Some(Value::Long(0))
    );
    let tid = get_thread_id(thread.clone(), Parameters::new(vec![java_thread.clone()]))?
        .expect("tid")
        .as_i64()?;
    assert!(tid > 0);

    // Create EventWriter on Java 21 (covers 5-arg EventWriter.<init>(JJJZZ)V and reuse!)
    let w1 = new_event_writer_1(thread.clone(), Parameters::default())
        .await?
        .expect("w1");
    let w2 = new_event_writer_1(thread.clone(), Parameters::default())
        .await?
        .expect("w2");
    assert_eq!(w1, w2);
    assert_eq!(
        get_event_writer_1(thread.clone(), Parameters::default())?,
        Some(w1.clone())
    );

    // exclude / isExcluded / include with null, non-thread (tid<=0), and real thread with writer
    let plain_obj = thread.object("java/lang/Object", "", &[]).await?;
    exclude(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    exclude(thread.clone(), Parameters::new(vec![plain_obj.clone()]))?;
    assert_eq!(
        is_excluded_0(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
        Some(Value::from(false))
    );
    exclude(thread.clone(), Parameters::new(vec![java_thread.clone()]))?;
    assert_eq!(
        is_excluded_0(thread.clone(), Parameters::new(vec![java_thread.clone()]))?,
        Some(Value::from(true))
    );

    // commit while excluded returns 0; include restores; commit while not recording / OOB returns 0
    begin_recording(thread.clone(), Parameters::default())?;
    assert_eq!(
        commit(thread.clone(), Parameters::new(vec![Value::Long(1)]))?,
        Some(Value::Long(0))
    );
    include(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
    include(thread.clone(), Parameters::new(vec![plain_obj]))?;
    include(thread.clone(), Parameters::new(vec![java_thread.clone()]))?;
    assert_eq!(
        is_excluded_0(thread.clone(), Parameters::new(vec![java_thread]))?,
        Some(Value::from(false))
    );
    assert_eq!(
        commit(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
        Some(Value::Long(0))
    );
    end_recording(thread.clone(), Parameters::default())?;
    assert_eq!(
        commit(thread.clone(), Parameters::new(vec![Value::Long(1)]))?,
        Some(Value::Long(0))
    );

    // flush_2 with null writer and with uncommitted=0, small requested (reuses buffer)
    flush_2(
        thread.clone(),
        Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(16)]),
    )?;
    flush_2(
        thread.clone(),
        Parameters::new(vec![w1.clone(), Value::Int(0), Value::Int(16)]),
    )?;

    // Empty frames -> getStackTraceId returns 0; registerStackFilter with non-null arrays
    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let c_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr_cls.clone(),
            vec!["a.B".to_object(&thread).await?],
        ))?,
    );
    let m_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr_cls,
            vec!["run".to_object(&thread).await?],
        ))?,
    );
    let fid = register_stack_filter(thread.clone(), Parameters::new(vec![c_arr, m_arr]))?
        .expect("fid")
        .as_i64()?;
    assert_eq!(
        get_stack_trace_id_0(thread.clone(), Parameters::new(vec![Value::Int(0)])).await?,
        Some(Value::Long(0))
    );
    assert_eq!(
        get_stack_trace_id_1(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Long(fid)])
        )
        .await?,
        Some(Value::Long(0))
    );

    // After destroyJFR, commit & flush_2 with no thread buffer return cleanly
    destroy_jfr(thread.clone(), Parameters::default())?;
    begin_recording(thread.clone(), Parameters::default())?;
    assert_eq!(
        commit(thread.clone(), Parameters::new(vec![Value::Long(1)]))?,
        Some(Value::Long(0))
    );
    flush_2(
        thread,
        Parameters::new(vec![w1, Value::Int(0), Value::Int(16)]),
    )?;
    Ok(())
}

#[tokio::test]
async fn test_capture_stack_trace_with_frames_filter_and_truncation() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassFile, ConstantPool, Method, MethodAccessFlags};

    let (vm, thread) = crate::test::java25_thread().await?;
    let gc = vm.garbage_collector();

    // Build a synthetic class `test/JfrStackHelper` with `outer(IJ)J` -> `inner(IJ)J` -> `JVM.getStackTraceId(IJ)J`.
    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("test/JfrStackHelper")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let jvm_cls = cp.add_class("jdk/jfr/internal/JVM")?;
    let get_st_ref = cp.add_method_ref(jvm_cls, "getStackTraceId", "(IJ)J")?;
    let inner_ref = cp.add_method_ref(this_cls, "inner", "(IJ)J")?;
    let outer_name = cp.add_utf8("outer")?;
    let inner_name = cp.add_utf8("inner")?;
    let desc = cp.add_utf8("(IJ)J")?;
    let code_name = cp.add_utf8("Code")?;

    let mk_method = |name_idx: u16, code: Vec<Instruction>| Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals: 3,
            code,
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    let cf = ClassFile {
        constant_pool: cp,
        this_class: this_cls,
        super_class: super_cls,
        methods: vec![
            mk_method(
                outer_name,
                vec![
                    Instruction::Iload_0,
                    Instruction::Lload_1,
                    Instruction::Invokestatic(inner_ref),
                    Instruction::Lreturn,
                ],
            ),
            mk_method(
                inner_name,
                vec![
                    Instruction::Iload_0,
                    Instruction::Lload_1,
                    Instruction::Invokestatic(get_st_ref),
                    Instruction::Lreturn,
                ],
            ),
        ],
        ..Default::default()
    };
    let helper_cls = ristretto_classloader::Class::from(None, cf)?;
    helper_cls.set_module_name(Some("jdk.jfr".to_string()))?;
    helper_cls.begin_initialization(1)?;
    helper_cls.complete_initialization()?;
    vm.class_loader()
        .read()
        .await
        .register(helper_cls.clone())
        .await?;
    let outer_m = helper_cls.try_get_method("outer", "(IJ)J")?;

    // 1. Register stack filter matching `test.JfrStackHelper#inner` -> inner is filtered out.
    let str_arr = thread.class("[Ljava/lang/String;").await?;
    let c_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr.clone(),
            vec!["test.JfrStackHelper".to_object(&thread).await?],
        ))?,
    );
    let m_arr = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((
            str_arr,
            vec!["inner".to_object(&thread).await?],
        ))?,
    );
    let fid = register_stack_filter(thread.clone(), Parameters::new(vec![c_arr, m_arr]))?
        .expect("fid")
        .as_i64()?;
    let trace_id = thread
        .execute(&helper_cls, &outer_m, &[Value::Int(0), Value::Long(fid)])
        .await?
        .expect("trace id")
        .as_i64()?;
    assert!(trace_id > 0);

    // 2. Stack depth = 1 with no filter -> triggers `collected.len() >= max_depth` truncation.
    set_stack_depth(thread.clone(), Parameters::new(vec![Value::Int(1)]))?;
    let trunc_id = thread
        .execute(&helper_cls, &outer_m, &[Value::Int(0), Value::Long(-1)])
        .await?
        .expect("trunc id")
        .as_i64()?;
    assert!(trunc_id > 0);
    Ok(())
}
