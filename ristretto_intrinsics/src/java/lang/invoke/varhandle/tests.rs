use super::*;

#[tokio::test]
async fn widening_float_return_does_not_allocate_java_objects() -> Result<()> {
    use ristretto_types::JavaObject;

    let (vm, thread) = crate::test::thread().await?;
    let source = thread.class("float").await?.to_object(&thread).await?;
    let target = thread.class("double").await?.to_object(&thread).await?;
    let collector = vm.garbage_collector();
    let before = collector.statistics()?.bytes_live;
    for n in [-0.0f32, 1.25, f32::MAX, f32::MIN_POSITIVE] {
        let value = adapt_value(&*thread, &source, &target, Some(Value::Float(n)))
            .await?
            .expect("double");
        assert_eq!(value.as_f64()?.to_bits(), f64::from(n).to_bits());
    }
    assert_eq!(collector.statistics()?.bytes_live, before);
    Ok(())
}

#[tokio::test]
async fn test_dispatch_field_instance_updates_by_offset() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let target = thread
        .object("java/lang/Integer", "I", &[Value::Int(10)])
        .await?;
    let class = thread.class("java/lang/Integer").await?;
    let offset = class.object_field_byte_offset("value")?;

    let result = dispatch_field_instance(
        AccessMode::GetAndSet,
        offset,
        &[target.clone(), Value::Int(12)],
    )?;
    assert_eq!(Some(Value::Int(10)), result);
    let result = dispatch_field_instance(
        AccessMode::GetAndAdd,
        offset,
        &[target.clone(), Value::Int(3)],
    )?;
    assert_eq!(Some(Value::Int(12)), result);
    let result = dispatch_field_instance(
        AccessMode::GetAndBitwiseAnd,
        offset,
        &[target.clone(), Value::Int(7)],
    )?;
    assert_eq!(Some(Value::Int(15)), result);
    let result = dispatch_field_instance(
        AccessMode::GetAndBitwiseXor,
        offset,
        &[target.clone(), Value::Int(2)],
    )?;
    assert_eq!(Some(Value::Int(7)), result);
    assert_eq!(Value::Int(5), target.as_object_ref()?.value("value")?);
    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_subword() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

    // Short (BE & LE, including negative sign-extension)
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Short,
        true,
        &[buffer.clone(), Value::Int(1), Value::Int(-0x1234)],
    )
    .await?;
    assert_eq!(
        Some(Value::Int(-0x1234)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Short,
            true,
            &[buffer.clone(), Value::Int(1)],
        )
        .await?
    );
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Short,
        false,
        &[buffer.clone(), Value::Int(3), Value::Int(0x1234)],
    )
    .await?;
    assert_eq!(
        Some(Value::Int(0x1234)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Short,
            false,
            &[buffer.clone(), Value::Int(3)],
        )
        .await?
    );

    // Char (zero-extended >= 0x8000)
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Char,
        true,
        &[buffer.clone(), Value::Int(1), Value::Int(0x89AB)],
    )
    .await?;
    assert_eq!(
        Some(Value::Int(0x89AB)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Char,
            true,
            &[buffer, Value::Int(1)],
        )
        .await?
    );
    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_int_long() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

    // Int (BE & LE)
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Int,
        true,
        &[buffer.clone(), Value::Int(1), Value::Int(0x1234_5678)],
    )
    .await?;
    assert_eq!(
        Some(Value::Int(0x1234_5678)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            true,
            &[buffer.clone(), Value::Int(1)],
        )
        .await?
    );
    assert_eq!(
        Some(Value::Int(0x7856_3412)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            false,
            &[buffer.clone(), Value::Int(1)],
        )
        .await?
    );

    // Long (BE & LE)
    let sample_long = 0x0123_4567_89AB_CDEFu64.cast_signed();
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Long,
        true,
        &[buffer.clone(), Value::Int(3), Value::Long(sample_long)],
    )
    .await?;
    assert_eq!(
        Some(Value::Long(sample_long)),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Long,
            true,
            &[buffer.clone(), Value::Int(3)],
        )
        .await?
    );
    assert_eq!(
        Some(Value::Long(sample_long.swap_bytes())),
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Long,
            false,
            &[buffer, Value::Int(3)],
        )
        .await?
    );
    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_floats() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

    // Float (raw NaN bits preserved)
    let nan_float = f32::from_bits(0x7FC0_1234);
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Float,
        true,
        &[buffer.clone(), Value::Int(5), Value::Float(nan_float)],
    )
    .await?;
    let read_float = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Float,
        true,
        &[buffer.clone(), Value::Int(5)],
    )
    .await?
    .expect("float");
    assert_eq!(read_float.as_f32()?.to_bits(), nan_float.to_bits());

    // Double (raw NaN bits preserved, LE)
    let nan_double = f64::from_bits(0x7FF8_0000_0000_5678);
    dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Double,
        false,
        &[buffer.clone(), Value::Int(7), Value::Double(nan_double)],
    )
    .await?;
    let read_double = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Double,
        false,
        &[buffer, Value::Int(7)],
    )
    .await?
    .expect("double");
    assert_eq!(read_double.as_f64()?.to_bits(), nan_double.to_bits());

    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_type_errors() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Null target -> NullPointerException
    let result = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Long,
        true,
        &[Value::Object(None), Value::Int(0)],
    )
    .await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(NullPointerException(_)))
    ));

    // Non-byte[] target -> ClassCastException
    let int_array = Value::new_object(gc, Reference::IntArray(vec![0; 4]));
    let result = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Int,
        true,
        &[int_array.clone(), Value::Int(0)],
    )
    .await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(ClassCastException { .. }))
    ));
    let result = dispatch_byte_array_view(
        &thread,
        AccessMode::Set,
        ByteArrayViewKind::Int,
        true,
        &[int_array, Value::Int(0), Value::Int(1)],
    )
    .await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(ClassCastException { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_oob_errors() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Out-of-bounds / negative / array shorter than element size (OpenJDK reports negative bound)
    let short_buf = Value::new_object(gc, Reference::ByteArray(vec![0i8; 4]));
    for bad_index in [-1, 0, 1] {
        let err = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Long,
            true,
            &[short_buf.clone(), Value::Int(bad_index)],
        )
        .await
        .expect_err("expected ArrayIndexOutOfBoundsException");
        let ristretto_types::Error::Throwable(throwable) = err else {
            panic!("expected Java Throwable, got {err:?}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/ArrayIndexOutOfBoundsException"
        );
        let message = thread
            .try_invoke(
                "java/lang/Throwable",
                "getMessage()Ljava/lang/String;",
                &[throwable],
            )
            .await?
            .as_string()?;
        assert_eq!(
            message,
            format!("Index {bad_index} out of bounds for length -3")
        );
    }
    let result = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Int,
        true,
        &[short_buf, Value::Int(1)],
    )
    .await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(
            ArrayIndexOutOfBoundsException {
                index: 1,
                length: 1
            }
        ))
    ));
    let eight_buf = Value::new_object(gc, Reference::ByteArray(vec![0i8; 8]));
    let result = dispatch_byte_array_view(
        &thread,
        AccessMode::Get,
        ByteArrayViewKind::Int,
        true,
        &[eight_buf, Value::Int(5)],
    )
    .await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(
            ArrayIndexOutOfBoundsException {
                index: 5,
                length: 5
            }
        ))
    ));

    Ok(())
}

#[tokio::test]
async fn test_byte_array_view_varhandle_caches_access_mode_type() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let long_array_class = thread.class("[J").await?.to_object(&thread).await?;
    let byte_order_class = thread.class("java/nio/ByteOrder").await?;
    let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

    let vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[long_array_class, big_endian],
        )
        .await?;

    assert!(matches!(
        classify_var_handle(&vh, AccessMode::Get),
        Some(VarHandleStorage::ByteArrayView {
            kind: ByteArrayViewKind::Long,
            big_endian: true
        })
    ));
    assert!(classify_var_handle(&vh, AccessMode::GetVolatile).is_none());

    let gc = vm.garbage_collector();
    let bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));
    let sample = 0x1122_3344_5566_7788i64;

    set(
        thread.clone(),
        Parameters::new(vec![
            vh.clone(),
            bytes.clone(),
            Value::Int(2),
            Value::Long(sample),
        ]),
    )
    .await?;
    assert!(cached_access_mode_type(&vh, AccessMode::Set)?.is_some());

    let first = get(
        thread.clone(),
        Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(2)]),
    )
    .await?;
    assert_eq!(Some(Value::Long(sample)), first);
    assert!(cached_access_mode_type(&vh, AccessMode::Get)?.is_some());

    // Second call uses the cached accessModeType
    let second = get(thread, Parameters::new(vec![vh, bytes, Value::Int(2)])).await?;
    assert_eq!(Some(Value::Long(sample)), second);

    Ok(())
}

#[tokio::test]
async fn test_byte_array_view_varhandle_java11_cache_and_oob() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::java11_thread().await?;
    let int_array_class = thread.class("[I").await?.to_object(&thread).await?;
    let byte_order_class = thread.class("java/nio/ByteOrder").await?;
    let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

    let vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[int_array_class, big_endian],
        )
        .await?;

    let gc = vm.garbage_collector();
    let bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 8]));

    set(
        thread.clone(),
        Parameters::new(vec![
            vh.clone(),
            bytes.clone(),
            Value::Int(1),
            Value::Int(0x1234_5678),
        ]),
    )
    .await?;
    // Java 11 caches MethodTypes in typesAndInvokers.methodType_table
    assert!(cached_access_mode_type(&vh, AccessMode::Set)?.is_some());

    let loaded = get(
        thread.clone(),
        Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(1)]),
    )
    .await?;
    assert_eq!(Some(Value::Int(0x1234_5678)), loaded);
    assert!(cached_access_mode_type(&vh, AccessMode::Get)?.is_some());

    // JDK 11 throws IndexOutOfBoundsException (not ArrayIndexOutOfBoundsException) with valid length 5
    let err = get(
        thread.clone(),
        Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(5)]),
    )
    .await
    .expect_err("expected IndexOutOfBoundsException on JDK 11");
    let ristretto_types::Error::Throwable(throwable) = err else {
        panic!("expected Java Throwable, got {err:?}");
    };
    assert_eq!(
        throwable.as_object_ref()?.class().name(),
        "java/lang/IndexOutOfBoundsException"
    );
    let message = thread
        .try_invoke(
            "java/lang/Throwable",
            "getMessage()Ljava/lang/String;",
            &[throwable],
        )
        .await?
        .as_string()?;
    assert_eq!(message, "Index 5 out of bounds for length 5");

    // Same for Set OOB on JDK 11
    let set_err = set(
        thread,
        Parameters::new(vec![vh, bytes, Value::Int(5), Value::Int(1)]),
    )
    .await
    .expect_err("expected IndexOutOfBoundsException on JDK 11 set");
    let ristretto_types::Error::Throwable(set_throwable) = set_err else {
        panic!("expected Java Throwable, got {set_err:?}");
    };
    assert_eq!(
        set_throwable.as_object_ref()?.class().name(),
        "java/lang/IndexOutOfBoundsException"
    );

    Ok(())
}

#[tokio::test]
async fn test_cached_member_name_and_final_field_rejection() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let int_array_class = thread.class("[I").await?.to_object(&thread).await?;
    let array_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[int_array_class],
        )
        .await?;

    let array = Value::new_object(vm.garbage_collector(), Reference::IntArray(vec![0; 4]));
    set(
        thread.clone(),
        Parameters::new(vec![
            array_vh.clone(),
            array.clone(),
            Value::Int(2),
            Value::Int(99),
        ]),
    )
    .await?;
    let vform = array_vh.as_object_ref()?.value("vform")?;
    assert!(cached_member_name(&vform, AccessMode::Set)?.is_some());

    // Second set reuses cached MemberName and updates value cleanly
    set(
        thread.clone(),
        Parameters::new(vec![
            array_vh.clone(),
            array.clone(),
            Value::Int(2),
            Value::Int(100),
        ]),
    )
    .await?;
    assert_eq!(
        Some(Value::Int(100)),
        get(
            thread.clone(),
            Parameters::new(vec![array_vh, array, Value::Int(2)]),
        )
        .await?
    );

    // Final static field must still throw UnsupportedOperationException on set
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;
    let string_class = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let field_name = "CASE_INSENSITIVE_ORDER".to_object(&thread).await?;
    let comparator_class = thread
        .class("java/util/Comparator")
        .await?
        .to_object(&thread)
        .await?;
    let final_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup, string_class, field_name, comparator_class],
        )
        .await?;

    let err = set(thread, Parameters::new(vec![final_vh, Value::Object(None)]))
        .await
        .expect_err("expected UnsupportedOperationException for final field set");
    let ristretto_types::Error::Throwable(throwable) = err else {
        panic!("expected Java Throwable, got {err:?}");
    };
    assert_eq!(
        throwable.as_object_ref()?.class().name(),
        "java/lang/UnsupportedOperationException"
    );
    Ok(())
}

#[tokio::test]
async fn test_byte_array_view_exact_and_adapted_call_site() -> Result<()> {
    use ristretto_classloader::Reference;

    let (vm, thread) = crate::test::thread().await?;
    let long_array_class = thread.class("[J").await?.to_object(&thread).await?;
    let byte_order_class = thread.class("java/nio/ByteOrder").await?;
    let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

    let vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[long_array_class, big_endian],
        )
        .await?;
    let exact_vh = thread
        .try_invoke(
            "java/lang/invoke/VarHandle",
            "withInvokeExactBehavior()Ljava/lang/invoke/VarHandle;",
            std::slice::from_ref(&vh),
        )
        .await?;

    // Build call-site MethodType (Object, int)long — mismatched vs exact (byte[], int)long
    let long_class = thread.class("long").await?.to_object(&thread).await?;
    let object_class = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let int_class = thread.class("int").await?.to_object(&thread).await?;
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let ptypes = Value::new_object(
        vm.garbage_collector(),
        Reference::try_from((class_array_class, vec![object_class, int_class]))?,
    );
    let adapted_site = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            &[long_class, ptypes],
        )
        .await?;

    let bytes = Value::new_object(vm.garbage_collector(), Reference::ByteArray(vec![0i8; 16]));
    let sample = 0x0F1E_2D3C_4B5A_6978i64;
    set(
        thread.clone(),
        Parameters::new(vec![
            vh.clone(),
            bytes.clone(),
            Value::Int(3),
            Value::Long(sample),
        ]),
    )
    .await?;

    // Exact VarHandle rejects mismatched call-site type
    let mut exact_params = Parameters::new(vec![exact_vh, bytes.clone(), Value::Int(3)]);
    exact_params.call_site_type = Some(adapted_site.clone());
    let exact_err = get(thread.clone(), exact_params).await;
    assert!(matches!(
        exact_err,
        Err(ristretto_types::Error::JavaError(WrongMethodTypeException(
            _
        )))
    ));

    // Non-exact VarHandle adapts (Object, int)long to (byte[], int)long and reads via fast path
    let mut adapted_params = Parameters::new(vec![vh, bytes, Value::Int(3)]);
    adapted_params.call_site_type = Some(adapted_site);
    let adapted_value = get(thread, adapted_params).await?;
    assert_eq!(Some(Value::Long(sample)), adapted_value);
    Ok(())
}

#[tokio::test]
async fn test_compare_and_exchange_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = compare_and_exchange(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_compare_and_exchange_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = compare_and_exchange_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_compare_and_exchange_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = compare_and_exchange_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_compare_and_set_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = compare_and_set(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get(thread, Parameters::default()).await;
    // With no arguments, get should return an error
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_add_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_add(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_add_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_add_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_add_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_add_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_and_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_and(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_and_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_and_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_and_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_and_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_or_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_or(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_or_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_or_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_or_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_or_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_xor_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_xor(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_xor_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_xor_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_bitwise_xor_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_bitwise_xor_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_set_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_set(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_set_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_set_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_and_set_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_and_set_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_opaque_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_opaque(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_volatile_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_volatile(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_opaque_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_opaque(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_volatile_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_volatile(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_weak_compare_and_set_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = weak_compare_and_set(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_weak_compare_and_set_acquire_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = weak_compare_and_set_acquire(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_weak_compare_and_set_plain_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = weak_compare_and_set_plain(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_weak_compare_and_set_release_requires_varhandle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = weak_compare_and_set_release(thread, Parameters::default()).await;
    assert!(result.is_err());
}
