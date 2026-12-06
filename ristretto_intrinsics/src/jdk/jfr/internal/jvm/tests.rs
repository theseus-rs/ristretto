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
