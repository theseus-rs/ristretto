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
    exact_params.set_call_site_type(adapted_site.clone());
    let exact_err = get(thread.clone(), exact_params).await;
    assert!(matches!(
        exact_err,
        Err(ristretto_types::Error::JavaError(WrongMethodTypeException(
            _
        )))
    ));

    // Non-exact VarHandle adapts (Object, int)long to (byte[], int)long and reads via fast path
    let mut adapted_params = Parameters::new(vec![vh, bytes, Value::Int(3)]);
    adapted_params.set_call_site_type(adapted_site);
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

#[test]
fn test_access_mode_metadata_and_helpers() {
    let all_modes = [
        AccessMode::Get,
        AccessMode::Set,
        AccessMode::GetVolatile,
        AccessMode::SetVolatile,
        AccessMode::GetAcquire,
        AccessMode::SetRelease,
        AccessMode::GetOpaque,
        AccessMode::SetOpaque,
        AccessMode::CompareAndSet,
        AccessMode::CompareAndExchange,
        AccessMode::CompareAndExchangeAcquire,
        AccessMode::CompareAndExchangeRelease,
        AccessMode::WeakCompareAndSetPlain,
        AccessMode::WeakCompareAndSet,
        AccessMode::WeakCompareAndSetAcquire,
        AccessMode::WeakCompareAndSetRelease,
        AccessMode::GetAndSet,
        AccessMode::GetAndSetAcquire,
        AccessMode::GetAndSetRelease,
        AccessMode::GetAndAdd,
        AccessMode::GetAndAddAcquire,
        AccessMode::GetAndAddRelease,
        AccessMode::GetAndBitwiseOr,
        AccessMode::GetAndBitwiseOrRelease,
        AccessMode::GetAndBitwiseOrAcquire,
        AccessMode::GetAndBitwiseAnd,
        AccessMode::GetAndBitwiseAndRelease,
        AccessMode::GetAndBitwiseAndAcquire,
        AccessMode::GetAndBitwiseXor,
        AccessMode::GetAndBitwiseXorRelease,
        AccessMode::GetAndBitwiseXorAcquire,
    ];
    for mode in all_modes {
        assert_ne!(mode.method_name(), "");
        assert!(mode.access_type_ordinal() <= 4);
    }

    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsShorts$ArrayHandle"),
        Some(ByteArrayViewKind::Short)
    );
    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsChars$ArrayHandle"),
        Some(ByteArrayViewKind::Char)
    );
    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsInts$ArrayHandle"),
        Some(ByteArrayViewKind::Int)
    );
    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsLongs$ArrayHandle"),
        Some(ByteArrayViewKind::Long)
    );
    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsFloats$ArrayHandle"),
        Some(ByteArrayViewKind::Float)
    );
    assert_eq!(
        byte_array_view_kind("java/lang/invoke/VarHandleByteArrayAsDoubles$ArrayHandle"),
        Some(ByteArrayViewKind::Double)
    );
    assert_eq!(byte_array_view_kind("java/lang/Object"), None);

    for (kind, name) in [
        (ByteArrayViewKind::Short, "short"),
        (ByteArrayViewKind::Char, "char"),
        (ByteArrayViewKind::Int, "int"),
        (ByteArrayViewKind::Long, "long"),
        (ByteArrayViewKind::Float, "float"),
        (ByteArrayViewKind::Double, "double"),
    ] {
        assert_eq!(byte_array_view_value_name(kind), name);
    }

    for cls in [
        "java/lang/invoke/VarHandleBooleans$Array",
        "java/lang/invoke/VarHandleBytes$Array",
        "java/lang/invoke/VarHandleShorts$Array",
        "java/lang/invoke/VarHandleChars$Array",
        "java/lang/invoke/VarHandleInts$Array",
        "java/lang/invoke/VarHandleLongs$Array",
        "java/lang/invoke/VarHandleFloats$Array",
        "java/lang/invoke/VarHandleDoubles$Array",
    ] {
        assert!(primitive_var_handle_value_type(cls).is_some());
    }
    assert!(primitive_var_handle_value_type("java/lang/Object").is_none());
}

#[test]
fn test_access_mode_update_and_numeric_helpers() -> Result<()> {
    assert_eq!(value_to_i64(&Value::Int(5))?, 5);
    assert_eq!(value_to_i64(&Value::Long(9))?, 9);
    assert!(value_to_i64(&Value::Float(1.0)).is_err());

    assert_eq!(apply_numeric_result(&Value::Int(0), 7)?, Value::Int(7));
    assert_eq!(apply_numeric_result(&Value::Long(0), 8)?, Value::Long(8));
    assert!(apply_numeric_result(&Value::Float(0.0), 1).is_err());

    assert!(AccessMode::Set.update(Value::Int(1), &[]).is_err());
    assert_eq!(
        AccessMode::Set.update(Value::Int(1), &[Value::Int(2)])?,
        (None, Some(Value::Int(2)))
    );
    assert_eq!(
        AccessMode::Get.update(Value::Int(1), &[Value::Int(2)])?,
        (Some(Value::Int(1)), None)
    );
    assert_eq!(
        AccessMode::CompareAndSet.update(Value::Int(5), &[Value::Int(5), Value::Int(9)])?,
        (Some(Value::Int(1)), Some(Value::Int(9)))
    );
    assert_eq!(
        AccessMode::CompareAndSet.update(Value::Int(5), &[Value::Int(4), Value::Int(9)])?,
        (Some(Value::Int(0)), None)
    );
    assert_eq!(
        AccessMode::CompareAndExchange.update(Value::Int(5), &[Value::Int(5), Value::Int(9)])?,
        (Some(Value::Int(5)), Some(Value::Int(9)))
    );
    assert_eq!(
        AccessMode::GetAndAdd.update(Value::Float(1.5), &[Value::Float(2.0)])?,
        (Some(Value::Float(1.5)), Some(Value::Float(3.5)))
    );
    assert_eq!(
        AccessMode::GetAndAdd.update(Value::Double(1.5), &[Value::Double(2.5)])?,
        (Some(Value::Double(1.5)), Some(Value::Double(4.0)))
    );
    assert_eq!(
        AccessMode::GetAndBitwiseOr.update(Value::Long(0b1010), &[Value::Long(0b0101)])?,
        (Some(Value::Long(0b1010)), Some(Value::Long(0b1111)))
    );

    // values_equal coverage across types
    assert!(values_equal(&Value::Long(3), &Value::Long(3)));
    assert!(values_equal(&Value::Float(1.5), &Value::Float(1.5)));
    assert!(values_equal(&Value::Double(2.5), &Value::Double(2.5)));
    assert!(values_equal(&Value::Object(None), &Value::Object(None)));
    assert!(!values_equal(&Value::Int(1), &Value::Long(1)));

    // widen_primitive coverage
    assert_eq!(widen_primitive(Value::Int(4), "short")?, Value::Int(4));
    assert_eq!(widen_primitive(Value::Int(4), "long")?, Value::Long(4));
    assert_eq!(widen_primitive(Value::Int(4), "float")?, Value::Float(4.0));
    assert_eq!(
        widen_primitive(Value::Int(4), "double")?,
        Value::Double(4.0)
    );
    assert_eq!(widen_primitive(Value::Long(4), "float")?, Value::Float(4.0));
    assert_eq!(
        widen_primitive(Value::Long(4), "double")?,
        Value::Double(4.0)
    );
    assert_eq!(
        widen_primitive(Value::Float(4.0), "double")?,
        Value::Double(4.0)
    );
    assert!(widen_primitive(Value::Double(4.0), "int").is_err());

    // array_element_if_non_null non-object/non-array/OOB
    assert!(array_element_if_non_null(&Value::Int(0), 0)?.is_none());
    Ok(())
}

#[test]
fn test_decode_encode_byte_array_view_all_endianness_and_errors() -> Result<()> {
    let mut buf2 = [0u8; 2];
    encode_byte_array_view(
        ByteArrayViewKind::Char,
        false,
        &Value::Int(0x1234),
        &mut buf2,
    )?;
    assert_eq!(
        decode_byte_array_view(ByteArrayViewKind::Char, false, &buf2)?,
        Value::Int(0x1234)
    );

    let mut buf4 = [0u8; 4];
    encode_byte_array_view(
        ByteArrayViewKind::Int,
        false,
        &Value::Int(0x1122_3344),
        &mut buf4,
    )?;
    assert_eq!(
        decode_byte_array_view(ByteArrayViewKind::Int, false, &buf4)?,
        Value::Int(0x1122_3344)
    );
    encode_byte_array_view(
        ByteArrayViewKind::Float,
        false,
        &Value::Float(1.25),
        &mut buf4,
    )?;
    assert_eq!(
        decode_byte_array_view(ByteArrayViewKind::Float, false, &buf4)?,
        Value::Float(1.25)
    );

    let mut buf8 = [0u8; 8];
    encode_byte_array_view(
        ByteArrayViewKind::Long,
        false,
        &Value::Long(0x1122_3344_5566_7788),
        &mut buf8,
    )?;
    assert_eq!(
        decode_byte_array_view(ByteArrayViewKind::Long, false, &buf8)?,
        Value::Long(0x1122_3344_5566_7788)
    );
    encode_byte_array_view(
        ByteArrayViewKind::Double,
        true,
        &Value::Double(3.5),
        &mut buf8,
    )?;
    assert_eq!(
        decode_byte_array_view(ByteArrayViewKind::Double, true, &buf8)?,
        Value::Double(3.5)
    );

    for kind in [
        ByteArrayViewKind::Short,
        ByteArrayViewKind::Char,
        ByteArrayViewKind::Int,
        ByteArrayViewKind::Long,
        ByteArrayViewKind::Float,
        ByteArrayViewKind::Double,
    ] {
        assert!(decode_byte_array_view(kind, true, &[0u8; 1]).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn test_adapt_value_all_conversions() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let int_cls = thread.class("int").await?.to_object(&thread).await?;
    let long_cls = thread.class("long").await?.to_object(&thread).await?;
    let float_cls = thread.class("float").await?.to_object(&thread).await?;
    let double_cls = thread.class("double").await?.to_object(&thread).await?;
    let void_cls = thread.class("void").await?.to_object(&thread).await?;
    let obj_cls = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let str_cls = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;

    // Target void discards value
    assert_eq!(
        adapt_value(&*thread, &int_cls, &void_cls, Some(Value::Int(1))).await?,
        None
    );
    // Void source (None) produces zero/null defaults
    assert_eq!(
        adapt_value(&*thread, &void_cls, &float_cls, None).await?,
        Some(Value::Float(0.0))
    );
    assert_eq!(
        adapt_value(&*thread, &void_cls, &double_cls, None).await?,
        Some(Value::Double(0.0))
    );
    assert_eq!(
        adapt_value(&*thread, &void_cls, &long_cls, None).await?,
        Some(Value::Long(0))
    );
    assert_eq!(
        adapt_value(&*thread, &void_cls, &int_cls, None).await?,
        Some(Value::Int(0))
    );
    assert_eq!(
        adapt_value(&*thread, &void_cls, &obj_cls, None).await?,
        Some(Value::Object(None))
    );
    // Primitive widening, boxing, unboxing, and ClassCastException
    assert_eq!(
        adapt_value(&*thread, &int_cls, &long_cls, Some(Value::Int(7))).await?,
        Some(Value::Long(7))
    );
    let boxed = adapt_value(&*thread, &int_cls, &obj_cls, Some(Value::Int(42)))
        .await?
        .expect("boxed");
    assert_eq!(
        adapt_value(&*thread, &obj_cls, &int_cls, Some(boxed.clone())).await?,
        Some(Value::Int(42))
    );
    assert!(matches!(
        adapt_value(&*thread, &obj_cls, &str_cls, Some(boxed)).await,
        Err(ristretto_types::Error::JavaError(ClassCastException { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn test_dispatch_field_instance_modes_and_errors() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let target = thread
        .object("java/lang/Integer", "I", &[Value::Int(10)])
        .await?;
    let class = thread.class("java/lang/Integer").await?;
    let offset = class.object_field_byte_offset("value")?;

    assert!(dispatch_field_instance(AccessMode::Get, offset, &[]).is_err());
    assert!(matches!(
        dispatch_field_instance(AccessMode::Get, offset, &[Value::Object(None)]),
        Err(ristretto_types::Error::JavaError(NullPointerException(_)))
    ));
    assert!(dispatch_field_instance(AccessMode::Get, 9999, std::slice::from_ref(&target)).is_err());

    assert_eq!(
        dispatch_field_instance(
            AccessMode::GetVolatile,
            offset,
            std::slice::from_ref(&target)
        )?,
        Some(Value::Int(10))
    );
    assert_eq!(
        dispatch_field_instance(
            AccessMode::GetAcquire,
            offset,
            std::slice::from_ref(&target)
        )?,
        Some(Value::Int(10))
    );
    assert_eq!(
        dispatch_field_instance(AccessMode::GetOpaque, offset, std::slice::from_ref(&target))?,
        Some(Value::Int(10))
    );

    dispatch_field_instance(
        AccessMode::SetVolatile,
        offset,
        &[target.clone(), Value::Int(20)],
    )?;
    dispatch_field_instance(
        AccessMode::SetRelease,
        offset,
        &[target.clone(), Value::Int(21)],
    )?;
    dispatch_field_instance(
        AccessMode::SetOpaque,
        offset,
        &[target.clone(), Value::Int(22)],
    )?;
    assert!(
        dispatch_field_instance(AccessMode::Set, offset, std::slice::from_ref(&target)).is_err()
    );

    assert_eq!(
        dispatch_field_instance(
            AccessMode::CompareAndSet,
            offset,
            &[target.clone(), Value::Int(22), Value::Int(30)]
        )?,
        Some(Value::Int(1))
    );
    assert_eq!(
        dispatch_field_instance(
            AccessMode::CompareAndSet,
            offset,
            &[target.clone(), Value::Int(22), Value::Int(40)]
        )?,
        Some(Value::Int(0))
    );
    assert_eq!(
        dispatch_field_instance(
            AccessMode::CompareAndExchange,
            offset,
            &[target.clone(), Value::Int(30), Value::Int(35)]
        )?,
        Some(Value::Int(30))
    );
    assert_eq!(
        dispatch_field_instance(
            AccessMode::GetAndBitwiseOr,
            offset,
            &[target, Value::Int(0x40)]
        )?,
        Some(Value::Int(35))
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_dispatch_array_modes_and_errors() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let int_arr = Value::new_object(gc, Reference::IntArray(vec![10, 20]));
    let obj = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;

    assert!(
        dispatch_array(&*thread, AccessMode::Get, &[])
            .await
            .is_err()
    );
    assert!(matches!(
        dispatch_array(
            &*thread,
            AccessMode::Get,
            &[Value::Object(None), Value::Int(0)]
        )
        .await,
        Err(ristretto_types::Error::JavaError(NullPointerException(_)))
    ));
    assert!(
        dispatch_array(&*thread, AccessMode::Get, &[Value::Int(1), Value::Int(0)])
            .await
            .is_err()
    );
    assert!(
        dispatch_array(&*thread, AccessMode::Get, &[obj, Value::Int(0)])
            .await
            .is_err()
    );
    assert!(
        dispatch_array(
            &*thread,
            AccessMode::Get,
            &[int_arr.clone(), Value::Int(-1)]
        )
        .await
        .is_err()
    );
    assert!(
        dispatch_array(&*thread, AccessMode::Get, &[int_arr.clone(), Value::Int(5)])
            .await
            .is_err()
    );

    assert_eq!(
        dispatch_array(
            &*thread,
            AccessMode::GetVolatile,
            &[int_arr.clone(), Value::Int(0)]
        )
        .await?,
        Some(Value::Int(10))
    );
    dispatch_array(
        &*thread,
        AccessMode::SetRelease,
        &[int_arr.clone(), Value::Int(0), Value::Int(15)],
    )
    .await?;
    assert_eq!(
        dispatch_array(
            &*thread,
            AccessMode::CompareAndSet,
            &[
                int_arr.clone(),
                Value::Int(0),
                Value::Int(15),
                Value::Int(25)
            ]
        )
        .await?,
        Some(Value::Int(1))
    );
    assert_eq!(
        dispatch_array(
            &*thread,
            AccessMode::CompareAndExchange,
            &[
                int_arr.clone(),
                Value::Int(0),
                Value::Int(25),
                Value::Int(30)
            ]
        )
        .await?,
        Some(Value::Int(25))
    );
    assert_eq!(
        dispatch_array(
            &*thread,
            AccessMode::GetAndAdd,
            &[int_arr, Value::Int(0), Value::Int(5)]
        )
        .await?,
        Some(Value::Int(30))
    );

    // Reference array ArrayStoreException check
    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let str_arr = Value::new_object(
        gc,
        Reference::try_from((str_arr_cls, vec![Value::Object(None)]))?,
    );
    let integer_obj = thread
        .object("java/lang/Integer", "I", &[Value::Int(1)])
        .await?;
    assert!(matches!(
        dispatch_array(
            &*thread,
            AccessMode::Set,
            &[str_arr, Value::Int(0), integer_obj]
        )
        .await,
        Err(ristretto_types::Error::JavaError(ArrayStoreException(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn test_dispatch_byte_array_view_extra_errors() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let buf = Value::new_object(vm.garbage_collector(), Reference::ByteArray(vec![0i8; 8]));
    assert!(
        dispatch_byte_array_view(&thread, AccessMode::Get, ByteArrayViewKind::Int, true, &[])
            .await
            .is_err()
    );
    assert!(
        dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            true,
            &[Value::Int(0), Value::Int(0)]
        )
        .await
        .is_err()
    );
    assert!(
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Int,
            true,
            &[buf.clone(), Value::Int(0)]
        )
        .await
        .is_err()
    );
    assert!(
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Int,
            true,
            &[Value::Int(0), Value::Int(0), Value::Int(1)]
        )
        .await
        .is_err()
    );
    assert!(
        dispatch_byte_array_view(
            &thread,
            AccessMode::GetVolatile,
            ByteArrayViewKind::Int,
            true,
            &[buf, Value::Int(0)]
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_varhandle_fast_path_and_multi_operand_adaptation() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let int_arr_cls = thread.class("[I").await?;
    let int_cls = thread.class("int").await?;
    let void_cls = thread.class("void").await?;
    let obj_cls = thread.class("java/lang/Object").await?;
    let int_arr_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[int_arr_cls.to_object(&thread).await?],
        )
        .await?;
    let arr = Value::new_object(gc, Reference::IntArray(vec![10, 20]));

    // Fast path via CallSiteSignature (exact match on Array Get/Set/CAS/CAE/GetAndAdd)
    let mut p_get = Parameters::new(vec![int_arr_vh.clone(), arr.clone(), Value::Int(0)]);
    p_get.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![int_arr_cls.clone(), int_cls.clone()].into(),
        return_type: int_cls.clone(),
    }));
    assert_eq!(get(thread.clone(), p_get).await?, Some(Value::Int(10)));

    let mut p_cas = Parameters::new(vec![
        int_arr_vh.clone(),
        arr.clone(),
        Value::Int(0),
        Value::Int(10),
        Value::Int(55),
    ]);
    p_cas.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![
            int_arr_cls.clone(),
            int_cls.clone(),
            int_cls.clone(),
            int_cls.clone(),
        ]
        .into(),
        return_type: thread.class("boolean").await?,
    }));
    assert_eq!(
        compare_and_set(thread.clone(), p_cas).await?,
        Some(Value::Int(1))
    );

    let mut exchange_params = Parameters::new(vec![
        int_arr_vh.clone(),
        arr.clone(),
        Value::Int(0),
        Value::Int(55),
        Value::Int(60),
    ]);
    exchange_params.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![
            int_arr_cls.clone(),
            int_cls.clone(),
            int_cls.clone(),
            int_cls.clone(),
        ]
        .into(),
        return_type: int_cls.clone(),
    }));
    assert_eq!(
        compare_and_exchange(thread.clone(), exchange_params).await?,
        Some(Value::Int(55))
    );

    // Mismatched CallSiteSignature with 2+ conversions triggers materialize_method_type + adapt_operands collector!
    let boxed_idx = thread
        .object("java/lang/Integer", "I", &[Value::Int(0)])
        .await?;
    let boxed_val = thread
        .object("java/lang/Integer", "I", &[Value::Int(77)])
        .await?;
    let mut p_adapt = Parameters::new(vec![int_arr_vh.clone(), arr.clone(), boxed_idx, boxed_val]);
    p_adapt.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![obj_cls.clone(), obj_cls.clone(), obj_cls.clone()].into(),
        return_type: void_cls.clone(),
    }));
    set(thread.clone(), p_adapt).await?;
    assert_eq!(
        get(
            thread.clone(),
            Parameters::new(vec![int_arr_vh.clone(), arr.clone(), Value::Int(0)])
        )
        .await?,
        Some(Value::Int(77))
    );

    // Incompatible CallSiteSignature -> WrongMethodTypeException
    let mut p_bad = Parameters::new(vec![int_arr_vh, arr]);
    p_bad.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![obj_cls].into(),
        return_type: void_cls,
    }));
    assert!(matches!(
        get(thread, p_bad).await,
        Err(ristretto_types::Error::JavaError(WrongMethodTypeException(
            _
        )))
    ));
    Ok(())
}

async fn build_test_vh_fields_class<T: Thread + 'static>(
    thread: &Arc<T>,
    name: &str,
) -> Result<Value> {
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field as CfField, FieldAccessFlags,
        FieldType, JavaString,
    };
    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class(name)?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let sf_name = cp.add_utf8("sval")?;
    let sf_nonvol = cp.add_utf8("snonvol")?;
    let sf_ref = cp.add_utf8("sref")?;
    let if_name = cp.add_utf8("ival")?;
    let if_prim = cp.add_utf8("iprim")?;
    let int_desc = cp.add_utf8("I")?;
    let str_desc = cp.add_utf8("Ljava/lang/String;")?;
    let class_file = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class: this_cls,
        super_class: super_cls,
        fields: vec![
            CfField {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::VOLATILE,
                name_index: sf_name,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            },
            CfField {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: sf_nonvol,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            },
            CfField {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: sf_ref,
                descriptor_index: str_desc,
                field_type: FieldType::Object(JavaString::from("java/lang/String")),
                attributes: Vec::new(),
            },
            CfField {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: if_name,
                descriptor_index: str_desc,
                field_type: FieldType::Object(JavaString::from("java/lang/String")),
                attributes: Vec::new(),
            },
            CfField {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: if_prim,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            },
        ],
        ..Default::default()
    };
    let cls = Class::from(None, class_file)?;
    cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
    cls.finalize_field_layout()?;
    thread.register_class(cls.clone()).await?;
    cls.to_object(thread).await
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_varhandle_static_and_instance_fields_fast_and_adapted() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let cls_obj = build_test_vh_fields_class(&thread, "TestVhFieldsA").await?;
    let cls = thread.class("TestVhFieldsA").await?;
    let int_cls = thread.class("int").await?;
    let str_cls = thread.class("java/lang/String").await?;
    let obj_cls = thread.class("java/lang/Object").await?;
    let void_cls = thread.class("void").await?;
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;

    let static_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup.clone(), cls_obj.clone(), "sval".to_object(&thread).await?, int_cls.to_object(&thread).await?],
        )
        .await?;
    let mut p_sget = Parameters::new(vec![static_vh.clone()]);
    p_sget.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: Vec::new().into(),
        return_type: int_cls.clone(),
    }));
    assert_eq!(get(thread.clone(), p_sget).await?, Some(Value::Int(0)));
    // Mismatched 0-param CallSiteSignature triggers materialize_method_type 0-param branch!
    let mut p_sget_long = Parameters::new(vec![static_vh.clone()]);
    p_sget_long.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: Vec::new().into(),
        return_type: thread.class("long").await?,
    }));
    assert_eq!(
        get(thread.clone(), p_sget_long).await?,
        Some(Value::Long(0))
    );

    set(
        thread.clone(),
        Parameters::new(vec![static_vh.clone(), Value::Int(10)]),
    )
    .await?;
    assert_eq!(
        compare_and_set(
            thread.clone(),
            Parameters::new(vec![static_vh.clone(), Value::Int(10), Value::Int(20)])
        )
        .await?,
        Some(Value::Int(1))
    );
    assert_eq!(
        compare_and_exchange(
            thread.clone(),
            Parameters::new(vec![static_vh.clone(), Value::Int(20), Value::Int(25)])
        )
        .await?,
        Some(Value::Int(20))
    );
    assert_eq!(
        get_and_add(
            thread.clone(),
            Parameters::new(vec![static_vh.clone(), Value::Int(5)])
        )
        .await?,
        Some(Value::Int(25))
    );
    assert_eq!(
        get_volatile(thread.clone(), Parameters::new(vec![static_vh])).await?,
        Some(Value::Int(30))
    );

    // Static reference field + instance reference field fast path & trivially_convertible direct_member
    let sref_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup.clone(), cls_obj.clone(), "sref".to_object(&thread).await?, str_cls.to_object(&thread).await?],
        )
        .await?;
    let mut p_sref = Parameters::new(vec![sref_vh.clone()]);
    p_sref.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: Vec::new().into(),
        return_type: str_cls.clone(),
    }));
    assert!(get(thread.clone(), p_sref).await?.expect("null").is_null());

    let inst_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup, cls_obj, "ival".to_object(&thread).await?, str_cls.to_object(&thread).await?],
        )
        .await?;
    let inst = Value::from_object(
        vm.garbage_collector(),
        ristretto_classloader::Object::new(cls.clone())?,
    );
    let hello = "hello".to_object(&thread).await?;
    let mut p_iset = Parameters::new(vec![inst_vh.clone(), inst.clone(), hello.clone()]);
    p_iset.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![cls.clone(), str_cls.clone()].into(),
        return_type: void_cls.clone(),
    }));
    set(thread.clone(), p_iset).await?;
    // Trivially convertible (Object, Object) -> void discards return value via direct_member
    let mut p_igas = Parameters::new(vec![inst_vh, inst, hello]);
    p_igas.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![obj_cls.clone(), obj_cls].into(),
        return_type: void_cls,
    }));
    assert_eq!(get_and_set(thread, p_igas).await?, None);
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_varhandle_subword_ref_array_view_and_indirect() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let int_cls = thread.class("int").await?;
    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let str_cls = thread.class("java/lang/String").await?;

    // Reference array fast path via CallSiteSignature
    let ref_arr_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[str_arr_cls.to_object(&thread).await?],
        )
        .await?;
    let sarr = Value::new_object(
        gc,
        Reference::try_from((str_arr_cls.clone(), vec![Value::Object(None)]))?,
    );
    let mut p_rget = Parameters::new(vec![ref_arr_vh, sarr, Value::Int(0)]);
    p_rget.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![str_arr_cls, int_cls.clone()].into(),
        return_type: str_cls,
    }));
    assert!(get(thread.clone(), p_rget).await?.expect("null").is_null());

    // Subword byte[] CAS delegates to JDK member path
    let byte_arr_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[thread.class("[B").await?.to_object(&thread).await?],
        )
        .await?;
    let bytes = Value::new_object(gc, Reference::ByteArray(vec![1i8, 2i8]));
    assert_eq!(
        compare_and_set(
            thread.clone(),
            Parameters::new(vec![
                byte_arr_vh,
                bytes,
                Value::Int(0),
                Value::Int(1),
                Value::Int(9)
            ])
        )
        .await?,
        Some(Value::Int(1))
    );

    // ByteArrayView fast path (CallSiteSignature) + ByteBufferView GetVolatile/SetVolatile (cold & cached)
    let be = thread
        .class("java/nio/ByteOrder")
        .await?
        .static_value("BIG_ENDIAN")?;
    let int_arr_mirror = thread.class("[I").await?.to_object(&thread).await?;
    let int_view_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[int_arr_mirror.clone(), be.clone()],
        )
        .await?;
    let view_bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 8]));
    let mut p_vget = Parameters::new(vec![int_view_vh.clone(), view_bytes.clone(), Value::Int(0)]);
    p_vget.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![thread.class("[B").await?, int_cls].into(),
        return_type: thread.class("int").await?,
    }));
    assert_eq!(get(thread.clone(), p_vget).await?, Some(Value::Int(0)));
    set(
        thread.clone(),
        Parameters::new(vec![
            int_view_vh.clone(),
            view_bytes.clone(),
            Value::Int(0),
            Value::Int(42),
        ]),
    )
    .await?;

    // ByteBufferViewVarHandle goes through invoke_via_method_handle (cold & cached)
    let bb_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteBufferViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[int_arr_mirror, be],
        )
        .await?;
    let bb = thread
        .try_invoke(
            "java/nio/ByteBuffer",
            "allocateDirect(I)Ljava/nio/ByteBuffer;",
            &[Value::Int(16)],
        )
        .await?;
    set_volatile(
        thread.clone(),
        Parameters::new(vec![
            bb_vh.clone(),
            bb.clone(),
            Value::Int(0),
            Value::Int(42),
        ]),
    )
    .await?;
    assert_eq!(
        get_volatile(
            thread.clone(),
            Parameters::new(vec![bb_vh.clone(), bb.clone(), Value::Int(0)])
        )
        .await?,
        Some(Value::Int(42))
    );
    assert_eq!(
        get_volatile(
            thread.clone(),
            Parameters::new(vec![bb_vh, bb, Value::Int(0)])
        )
        .await?,
        Some(Value::Int(42))
    );

    // IndirectVarHandle via insertCoordinates (hits IndirectVarHandle cache & invoke_via_method_handle)
    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let boxed_zero = thread
        .object("java/lang/Integer", "I", &[Value::Int(0)])
        .await?;
    let coords = Value::new_object(gc, Reference::try_from((obj_arr_cls, vec![boxed_zero]))?);
    let indirect_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "insertCoordinates(Ljava/lang/invoke/VarHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/VarHandle;",
            &[int_view_vh, Value::Int(1), coords],
        )
        .await?;
    assert_eq!(
        get(
            thread.clone(),
            Parameters::new(vec![indirect_vh.clone(), view_bytes.clone()])
        )
        .await?,
        Some(Value::Int(42))
    );
    assert_eq!(
        get(thread, Parameters::new(vec![indirect_vh, view_bytes])).await?,
        Some(Value::Int(42))
    );
    Ok(())
}

#[tokio::test]
async fn test_varhandle_all_byte_array_views_and_fast_path_rejections() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let be = thread
        .class("java/nio/ByteOrder")
        .await?
        .static_value("BIG_ENDIAN")?;
    let bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

    // Exercise byte_array_view_kind & byte_array_view_value_name for Short, Char, Float, Double
    for arr_desc in ["[S", "[C", "[F", "[D"] {
        let vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
                &[thread.class(arr_desc).await?.to_object(&thread).await?, be.clone()],
            )
            .await?;
        assert!(classify_var_handle(&vh, AccessMode::Get).is_some());
        let _ = get(
            thread.clone(),
            Parameters::new(vec![vh, bytes.clone(), Value::Int(0)]),
        )
        .await?;
    }

    // Exercise direct_fast_signature_and_mode_ok false branches:
    // 1) subword CAS returns false, 2) wrong arg count returns false, 3) unsupported final field Set returns false
    let byte_arr_cls = thread.class("[B").await?;
    let int_cls = thread.class("int").await?;
    let bool_cls = thread.class("boolean").await?;
    let byte_cls = thread.class("byte").await?;
    let byte_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[byte_arr_cls.to_object(&thread).await?],
        )
        .await?;
    let mut p_sub = Parameters::new(vec![
        byte_vh,
        bytes,
        Value::Int(0),
        Value::Int(0),
        Value::Int(5),
    ]);
    p_sub.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![byte_arr_cls, int_cls, byte_cls.clone(), byte_cls].into(),
        return_type: bool_cls,
    }));
    assert_eq!(
        compare_and_set(thread.clone(), p_sub).await?,
        Some(Value::Int(1))
    );

    // Unsupported mode (Set on final static field) via CallSiteSignature hits `!supported => return Ok(false)`
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;
    let comp_cls = thread.class("java/util/Comparator").await?;
    let final_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[
                lookup,
                thread.class("java/lang/String").await?.to_object(&thread).await?,
                "CASE_INSENSITIVE_ORDER".to_object(&thread).await?,
                comp_cls.to_object(&thread).await?,
            ],
        )
        .await?;
    let mut p_final = Parameters::new(vec![final_vh, Value::Object(None)]);
    p_final.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![comp_cls].into(),
        return_type: thread.class("void").await?,
    }));
    assert!(set(thread, p_final).await.is_err());
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_varhandle_prim_instance_nonvol_static_and_java11_fallback() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let cls_obj = build_test_vh_fields_class(&thread, "TestVhFieldsB").await?;
    let cls = thread.class("TestVhFieldsB").await?;
    let int_cls = thread.class("int").await?;
    let void_cls = thread.class("void").await?;
    let lookup = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
            &[] as &[Value],
        )
        .await?;

    // Primitive instance field fast path + non-volatile static field load/store/bitwise
    let iprim_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup.clone(), cls_obj.clone(), "iprim".to_object(&thread).await?, int_cls.to_object(&thread).await?],
        )
        .await?;
    let inst = Value::from_object(
        vm.garbage_collector(),
        ristretto_classloader::Object::new(cls.clone())?,
    );
    let mut p_set = Parameters::new(vec![iprim_vh.clone(), inst.clone(), Value::Int(12)]);
    p_set.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![cls.clone(), int_cls.clone()].into(),
        return_type: void_cls,
    }));
    set(thread.clone(), p_set).await?;
    let mut p_get = Parameters::new(vec![iprim_vh, inst]);
    p_get.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![cls].into(),
        return_type: int_cls.clone(),
    }));
    assert_eq!(get(thread.clone(), p_get).await?, Some(Value::Int(12)));

    let snonvol_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles$Lookup",
            "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[lookup, cls_obj, "snonvol".to_object(&thread).await?, int_cls.to_object(&thread).await?],
        )
        .await?;
    set_opaque(
        thread.clone(),
        Parameters::new(vec![snonvol_vh.clone(), Value::Int(5)]),
    )
    .await?;
    assert_eq!(
        get_opaque(thread.clone(), Parameters::new(vec![snonvol_vh.clone()])).await?,
        Some(Value::Int(5))
    );
    assert_eq!(
        get_and_bitwise_or(
            thread.clone(),
            Parameters::new(vec![snonvol_vh, Value::Int(2)])
        )
        .await?,
        Some(Value::Int(5))
    );

    // Adapted byte-buffer-view GetVolatile hits resolve_member(storage=None, adapting=true)
    let be = thread
        .class("java/nio/ByteOrder")
        .await?
        .static_value("BIG_ENDIAN")?;
    let view_vh = thread
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "byteBufferViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
            &[thread.class("[I").await?.to_object(&thread).await?, be],
        )
        .await?;
    let bb = thread
        .try_invoke(
            "java/nio/ByteBuffer",
            "allocateDirect(I)Ljava/nio/ByteBuffer;",
            &[Value::Int(16)],
        )
        .await?;
    let mut p_adapt_vol = Parameters::new(vec![view_vh, bb, Value::Int(0)]);
    p_adapt_vol.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![thread.class("java/lang/Object").await?, int_cls].into(),
        return_type: thread.class("long").await?,
    }));
    assert_eq!(
        get_volatile(thread, p_adapt_vol).await?,
        Some(Value::Long(0))
    );

    // Java 11: CallSiteSignature on array Set hits missing `implClass` fallback & cached_access_handle
    let (vm11, thread11) = crate::test::java11_thread().await?;
    let arr11_cls = thread11.class("[I").await?;
    let handle11 = thread11
        .try_invoke(
            "java/lang/invoke/MethodHandles",
            "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
            &[arr11_cls.to_object(&thread11).await?],
        )
        .await?;
    let arr11 = Value::new_object(vm11.garbage_collector(), Reference::IntArray(vec![0; 2]));
    let int11 = thread11.class("int").await?;
    let mut p11 = Parameters::new(vec![handle11, arr11, Value::Int(0), Value::Int(3)]);
    p11.set_call_site_signature(Arc::new(CallSiteSignature {
        parameter_types: vec![arr11_cls, int11.clone(), int11].into(),
        return_type: thread11.class("void").await?,
    }));
    set(thread11, p11).await?;
    Ok(())
}
