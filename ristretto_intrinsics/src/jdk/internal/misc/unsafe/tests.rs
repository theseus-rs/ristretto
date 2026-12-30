use super::*;
use crate::java::lang::class::get_class;
use ristretto_classfile::JavaStr;
use ristretto_classloader::{FlatReference, Object, Reference, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::OutOfMemoryError;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn native_object_and_array_allocations_await_exhausted_heap_recovery() -> Result<()> {
    use ristretto_gc::{GarbageCollector, Gc, Trace};
    struct LiveBytes(Vec<u8>);
    // SAFETY: this fixture contains no outgoing GC references.
    #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
    unsafe impl Trace for LiveBytes {
        fn trace(&self, _: &GarbageCollector) {}
        fn external_size(&self) -> usize {
            self.0.len()
        }
    }
    const LIMIT: usize = 16 * 1024 * 1024;
    for _compact in [false] {
        let gc = GarbageCollector::with_config(
            ristretto_gc::Configuration::builder()
                .diagnostics(true)
                .threads(2)
                .max_heap_bytes(LIMIT)
                .allocation_threshold(usize::MAX)
                .build(),
        );
        let vm = ristretto_vm::VM::new(
            ristretto_vm::ConfigurationBuilder::new()
                .garbage_collector(gc.clone())
                .build()?,
        )
        .await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let class = thread.class("java/lang/Object").await?;
        let class_object = class.to_object(&thread).await?;
        gc.collect_full()?;
        gc.collect_full()?;
        let overhead = Gc::allocation_size(&LiveBytes(Vec::new()))?;
        let length = LIMIT - gc.managed_bytes() - overhead;
        let live = Gc::try_new_async(&gc, LiveBytes(vec![7; length])).await?;
        let before = gc.diagnostics();
        let object =
            allocate_instance(thread.clone(), Parameters::new(vec![class_object.clone()])).await;
        assert!(matches!(
            object,
            Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
        ));
        let array = crate::java::lang::class::get_interfaces_0(
            thread.clone(),
            Parameters::new(vec![class_object]),
        )
        .await;
        assert!(matches!(
            array,
            Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
        ));
        let after = gc.diagnostics();
        assert_eq!(
            after.allocation_recovery.count,
            before.allocation_recovery.count
        );
        assert!(after.async_allocation_recovery.count > before.async_allocation_recovery.count);
        assert!(live.0.iter().all(|&byte| byte == 7));
        assert!(gc.managed_bytes() <= LIMIT);
    }
    Ok(())
}

#[tokio::test]
async fn test_compare_and_set_reference_field_uses_identity() -> Result<()> {
    let (_vm, thread) = crate::test::java25_thread().await?;
    let vm = thread.vm()?;
    let class = thread.class("java/lang/Object").await?;
    let current = Value::from_object(vm.garbage_collector(), Object::new(class.clone())?);
    let distinct = Value::from_object(vm.garbage_collector(), Object::new(class)?);
    // Equal fields do not make two allocations the same Java reference.
    assert_eq!(current, distinct);
    let holder_class = thread
        .class("java/util/concurrent/atomic/AtomicReference")
        .await?;
    let offset = i64::try_from(holder_class.object_field_byte_offset("value")?)?;
    let mut holder = Object::new(holder_class)?;
    holder.set_value("value", current.clone())?;
    let holder = Value::from_object(vm.garbage_collector(), holder);
    let parameters = Parameters::new(vec![
        holder.clone(),
        Value::Long(offset),
        distinct,
        Value::Object(None),
    ]);
    assert_eq!(
        compare_and_set_reference(thread.clone(), parameters).await?,
        Some(Value::Int(0))
    );
    let observed = holder.as_object_ref()?.value("value")?;
    assert!(
        matches!((&observed, &current), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
    );

    let parameters = Parameters::new(vec![
        holder.clone(),
        Value::Long(offset),
        current.clone(),
        Value::Object(None),
    ]);
    assert_eq!(
        compare_and_set_reference(thread.clone(), parameters).await?,
        Some(Value::Int(1))
    );
    assert!(holder.as_object_ref()?.value("value")?.is_null());
    let parameters = Parameters::new(vec![
        holder.clone(),
        Value::Long(offset),
        Value::Object(None),
        current,
    ]);
    assert_eq!(
        compare_and_set_reference(thread.clone(), parameters).await?,
        Some(Value::Int(1))
    );
    let parameters = Parameters::new(vec![
        holder,
        Value::Long(offset),
        Value::Object(None),
        Value::Object(None),
    ]);
    assert_eq!(
        compare_and_set_reference(thread, parameters).await?,
        Some(Value::Int(0))
    );
    Ok(())
}

/// Creates a java.lang.reflect.Field for testing purposes.
async fn create_field<T: Thread + 'static>(thread: &T) -> Result<Value> {
    let string_class = thread.class("java/lang/String").await?;
    let string_class_object = string_class.to_object(thread).await?;
    let descriptor = "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IZILjava/lang/String;[B";
    let parameters = vec![
        string_class_object,              // Declaring Class
        "value".to_object(thread).await?, // Field name
        Value::Object(None),              // Type
        Value::Int(0),                    // Modifiers
        Value::from(false),               // Trusted Final
        Value::Int(0),                    // Slot
        "[B".to_object(thread).await?,    // Signature
        Value::Object(None),              // Annotations
    ];
    thread
        .object("java/lang/reflect/Field", descriptor, &parameters)
        .await
}

#[tokio::test]
async fn test_address_size_0() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await?;
    let result = address_size_0(thread, Parameters::default())?;
    let pointer_size = i32::try_from(REFERENCE_SIZE)?;
    assert_eq!(result, Some(Value::Int(pointer_size)));
    Ok(())
}

#[tokio::test]
async fn test_allocate_instance() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("java.lang.Object").await?;
    let class_object = class.to_object(&thread).await?;
    let mut parameters = Parameters::default();
    parameters.push(class_object);
    let result = allocate_instance(thread, parameters).await?;
    assert!(matches!(result, Some(Value::Object(_))));
    Ok(())
}

#[tokio::test]
async fn test_allocate_memory_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(1024); // Request 1024 bytes
    let result = allocate_memory_0(thread, parameters)?;
    let addr = result.expect("address").as_i64()?;
    assert!(
        addr != 0 && addr % 4096 == 0,
        "Expected page-aligned non-zero managed memory address, got {addr}"
    );
    Ok(())
}

#[tokio::test]
async fn test_allocate_memory_0_out_of_memory() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(512 * 1024 * 1024 + 1);
    let result = allocate_memory_0(thread, parameters);
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn test_array_base_offset_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = array_base_offset_0(thread, Parameters::default())?;
    assert_eq!(result, Some(Value::Int(0)));
    Ok(())
}

#[tokio::test]
async fn test_array_index_scale_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let tests = vec![
        ("[Z", BOOLEAN_SIZE),
        ("[B", BYTE_SIZE),
        ("[C", CHAR_SIZE),
        ("[S", SHORT_SIZE),
        ("[I", INT_SIZE),
        ("[F", FLOAT_SIZE),
        ("[J", LONG_SIZE),
        ("[D", DOUBLE_SIZE),
        ("[Ljava/lang/Object;", REFERENCE_SIZE),
        ("[[I", REFERENCE_SIZE),
        ("[[[Ljava/lang/Object;", REFERENCE_SIZE),
    ];

    for (class_name, expected_scale) in tests {
        let expected_scale = i32::try_from(expected_scale)?;
        let class = thread.class(class_name).await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = array_index_scale_0(thread.clone(), parameters)
            .await?
            .expect("scale");
        let scale = result.as_i32()?;
        assert_eq!(expected_scale, scale);
    }

    Ok(())
}

#[tokio::test]
async fn test_compare_and_exchange_int() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // Test with a raw offset (no object)
    let mut parameters = Parameters::default();
    parameters.push(Value::Object(None)); // null object
    parameters.push_long(42); // offset (used as current value when object is null)
    parameters.push_int(42); // expected value
    parameters.push_int(100); // new value
    let result = compare_and_exchange_int(thread, parameters).await?;
    // When object is null, it uses offset as the current value
    assert_eq!(result, Some(Value::Int(42)));
    Ok(())
}

#[tokio::test]
async fn test_compare_and_exchange_long() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // Test with a raw offset (no object)
    let mut parameters = Parameters::default();
    parameters.push(Value::Object(None)); // null object
    parameters.push_long(42); // offset (used as current value when object is null)
    parameters.push_long(42); // expected value
    parameters.push_long(100); // new value
    let result = compare_and_exchange_long(thread, parameters).await?;
    // When object is null, it uses offset as the current value
    assert_eq!(result, Some(Value::Long(42)));
    Ok(())
}

#[tokio::test]
async fn test_compare_and_exchange_object() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await?;
    // Test with an object that has fields
    let class = thread.class("java/lang/Object").await?;
    let object = Object::new(class)?;
    let reference = Reference::Object(object);
    let object_value = Value::new_object(thread.vm()?.garbage_collector(), reference);

    let mut parameters = Parameters::default();
    parameters.push(object_value);
    parameters.push_long(0); // offset
    parameters.push(Value::Object(None)); // expected value
    parameters.push(Value::Object(None)); // new value
    // TODO: verify results
    let _ = compare_and_exchange_object(thread, parameters).await;
    Ok(())
}

#[tokio::test]
async fn test_compare_and_exchange_reference() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // Test with an object that has fields
    let class = thread.class("java/lang/Object").await?;
    let object = Object::new(class)?;
    let reference = Reference::Object(object);
    let object_value = Value::new_object(thread.vm()?.garbage_collector(), reference);

    let mut parameters = Parameters::default();
    parameters.push(object_value);
    parameters.push_long(0); // offset
    parameters.push(Value::Object(None)); // expected value
    parameters.push(Value::Object(None)); // new value
    // TODO: verify results
    let _ = compare_and_exchange_reference(thread, parameters).await;
    Ok(())
}

#[tokio::test]
async fn test_copy_swap_memory_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;

    // Create source and destination short arrays
    let source: Vec<i16> = vec![0x0102, 0x0304, 0x0506, 0x0708];
    let dest: Vec<i16> = vec![0, 0, 0, 0];

    let source_ref = Reference::from(source);
    let dest_ref = Reference::from(dest);

    let source_value = Value::new_object(thread.vm()?.garbage_collector(), source_ref);
    let dest_value = Value::new_object(thread.vm()?.garbage_collector(), dest_ref);

    let mut parameters = Parameters::default();
    parameters.push(source_value);
    parameters.push_long(0); // source offset
    parameters.push(dest_value.clone());
    parameters.push_long(0); // dest offset
    parameters.push_long(8); // 8 bytes (4 shorts)
    parameters.push_long(2); // element size = 2 (short)

    let result = copy_swap_memory_0(thread, parameters)?;
    assert_eq!(result, None);

    // After byte swap, 0x0102 becomes 0x0201, etc.
    let dest_guard = dest_value.as_reference()?;
    if let FlatReference::ShortArray(arr) = &*dest_guard {
        assert!(arr.iter().copied().eq([0x0201, 0x0403, 0x0605, 0x0807]));
    }

    Ok(())
}

#[tokio::test]
async fn test_copy_memory_0_array_paths() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let source = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4]));
    let destination = Value::new_object(gc, Reference::from(vec![0i8; 4]));
    let parameters = Parameters::new(vec![
        source.clone(),
        Value::Long(1),
        destination.clone(),
        Value::Long(0),
        Value::Long(3),
    ]);
    assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);
    {
        let destination_guard = destination.as_reference()?;
        let FlatReference::ByteArray(bytes) = &*destination_guard else {
            panic!("expected byte array");
        };
        assert_eq!(&[2, 3, 4, 0], *bytes);
    }

    let parameters = Parameters::new(vec![
        source.clone(),
        Value::Long(4),
        destination,
        Value::Long(0),
        Value::Long(1),
    ]);
    assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);

    let object = Value::new_object(
        gc,
        Reference::Object(Object::new(thread.class("java/lang/Object").await?)?),
    );
    let destination = Value::new_object(gc, Reference::from(vec![0i8; 1]));
    let parameters = Parameters::new(vec![
        object,
        Value::Long(0),
        destination,
        Value::Long(0),
        Value::Long(1),
    ]);
    assert_eq!(None, copy_memory_0(thread.clone(), parameters)?);

    let parameters = Parameters::new(vec![
        Value::Int(1),
        Value::Long(0),
        Value::Int(2),
        Value::Long(0),
        Value::Long(1),
    ]);
    assert_eq!(None, copy_memory_0(thread, parameters)?);
    Ok(())
}

#[tokio::test]
async fn test_reference_field_errors_include_context() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::Object(Object::new(thread.class("java/lang/Object").await?)?),
    );

    let parameters = Parameters::new(vec![object.clone(), Value::Long(100)]);
    let error = get_reference(thread.clone(), parameters)
        .await
        .expect_err("invalid offset");
    assert!(error.to_string().contains("Unsafe get field failed"));

    let parameters = Parameters::new(vec![object, Value::Long(100), Value::Object(None)]);
    let error = put_reference(thread, parameters)
        .await
        .expect_err("invalid offset");
    assert!(error.to_string().contains("Unsafe put field failed"));
    Ok(())
}

#[tokio::test]
async fn test_define_anonymous_class_0() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
    // Create class file bytes from Minimum.class
    let class_bytes = include_bytes!("../../../../../../classes/Minimum.class");
    let bytes: &[i8] = zerocopy::transmute_ref!(class_bytes.as_slice());
    let bytes_value = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(bytes.to_vec()),
    );

    // Get host class (java.lang.Object)
    let host_class = thread.class("java/lang/Object").await?;
    let host_class_object = host_class.to_object(&thread).await?;

    let mut parameters = Parameters::default();
    parameters.push(host_class_object);
    parameters.push(bytes_value);
    parameters.push(Value::Object(None)); // cp_patches (null)

    let result = define_anonymous_class_0(thread.clone(), parameters).await?;
    assert!(result.is_some());
    // The result should be a Class object
    let class_value = result.expect("class");
    assert!(matches!(class_value, Value::Object(Some(_))));
    let anonymous_class = get_class(&thread, &class_value).await?;
    assert_eq!(host_class.module_name()?, anonymous_class.module_name()?);
    assert!(!anonymous_class.is_hidden());

    // Defining a second anonymous class from identical bytes produces a distinct class.
    let bytes_value_2 = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(bytes.to_vec()),
    );
    let mut params2 = Parameters::default();
    params2.push(host_class.to_object(&thread).await?);
    params2.push(bytes_value_2);
    params2.push(Value::Object(None));
    let class_value_2 = define_anonymous_class_0(thread.clone(), params2)
        .await?
        .expect("second anonymous class");
    let anonymous_class_2 = get_class(&thread, &class_value_2).await?;
    assert_ne!(anonymous_class.name(), anonymous_class_2.name());
    Ok(())
}

#[tokio::test]
async fn test_define_class_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    // Create class file bytes from Minimum.class
    let class_bytes = include_bytes!("../../../../../../classes/Minimum.class");
    let bytes: &[i8] = zerocopy::transmute_ref!(class_bytes.as_slice());
    let bytes_len = bytes.len();
    let bytes_value = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(bytes.to_vec()),
    );

    // Create the class name
    let class_name = "Minimum".to_object(&thread).await?;

    let mut parameters = Parameters::default();
    parameters.push(class_name);
    parameters.push(bytes_value);
    parameters.push_int(0); // offset
    parameters.push_int(i32::try_from(bytes_len)?); // length
    parameters.push(Value::Object(None)); // classLoader (null = bootstrap)
    parameters.push(Value::Object(None)); // protectionDomain (null)

    let result = define_class_0(thread.clone(), parameters).await?;
    assert!(result.is_some());
    // The result should be a Class object
    let class_value = result.expect("class");
    assert!(matches!(class_value, Value::Object(Some(_))));
    let component = get_class(&thread, &class_value).await?;
    let defining_loader = component
        .class_loader()?
        .expect("bootstrap loader metadata");
    assert_eq!(
        defining_loader.loader_type(),
        Some(ristretto_classloader::ClassLoaderType::Bootstrap)
    );
    for name in ["[LMinimum;", "[[LMinimum;"] {
        let array = thread.class(name).await?;
        assert_eq!(array.class_loader()?, Some(defining_loader.clone()));
        let cached = defining_loader
            .find_loaded(JavaStr::try_from_str(name)?)
            .await
            .expect("bootstrap array cache");
        assert!(Arc::ptr_eq(&array, &cached));
    }
    Ok(())
}

#[tokio::test]
async fn test_ensure_class_initialized_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let string_class = thread.class("java/lang/String").await?;
    let class_object = string_class.to_object(&thread).await?;
    let mut parameters = Parameters::default();
    parameters.push(class_object);
    let result = ensure_class_initialized_0(thread, parameters).await?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_free_memory_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // First allocate memory, then free it
    let mut alloc_params = Parameters::default();
    alloc_params.push_long(64);
    let result = allocate_memory_0(thread.clone(), alloc_params)?;
    let addr = result.expect("address").as_i64()?;
    let mut free_params = Parameters::default();
    free_params.push_long(addr);
    let result = free_memory_0(thread, free_params)?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_full_fence() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = full_fence(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_get_load_average_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let loadavg = Reference::from(vec![-1.0f64; 3]);
    let loadavg_value = Value::new_object(thread.vm()?.garbage_collector(), loadavg);
    let mut parameters = Parameters::default();
    parameters.push(loadavg_value.clone());
    parameters.push_int(3); // nelems
    let result = get_load_average_0(thread, parameters)?;
    let guard = loadavg_value.as_reference()?;
    let FlatReference::DoubleArray(array) = &*guard else {
        panic!("Expected DoubleArray");
    };
    if cfg!(windows) {
        // sysinfo reports unsupported on Windows; preserve the caller's array.
        assert_eq!(result, Some(Value::Int(-1)));
        assert_eq!(*array, &[-1.0; 3]);
    } else {
        assert_eq!(result, Some(Value::Int(3)));
        assert!(array.iter().all(|average| *average >= 0.0));
    }
    Ok(())
}

#[tokio::test]
async fn test_get_uncompressed_object() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(0); // null address
    let result = get_uncompressed_object(thread.clone(), parameters)?;
    assert_eq!(result, Some(Value::Object(None)));

    // Store a live flat object header address into native memory and recover it.
    let string = "uncompressed-oop".to_object(&thread).await?;
    let Value::Object(Some(gc_object)) = &string else {
        panic!("expected live string object");
    };
    let raw_addr = i64::try_from(gc_object.header_ptr() as usize)?;
    let slot_addr = vm
        .native_memory()
        .allocate(size_of::<i64>())
        .expect("allocate oop slot");
    vm.native_memory().write_i64(slot_addr, raw_addr);

    let recovered = get_uncompressed_object(
        thread.clone(),
        Parameters::new(vec![Value::Long(slot_addr)]),
    )?
    .expect("recovered object");
    assert_eq!(recovered, string);

    // Also validate direct header address recovery.
    let direct = get_uncompressed_object(thread, Parameters::new(vec![Value::Long(raw_addr)]))?
        .expect("direct object");
    assert_eq!(direct, string);

    vm.native_memory().free(slot_addr);
    Ok(())
}

#[tokio::test]
async fn test_is_big_endian_0() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await?;
    let result = is_big_endian_0(thread, Parameters::default())?;
    let big_endian = cfg!(target_endian = "big");
    assert_eq!(result, Some(Value::from(big_endian)));
    Ok(())
}

#[tokio::test]
async fn test_load_fence() -> Result<()> {
    let (_vm, thread) = crate::test::java17_thread().await?;
    let result = load_fence(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_object_field_offset_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let field = create_field(&thread).await?;
    let mut parameters = Parameters::default();
    parameters.push(field);
    let value = object_field_offset_0(thread, parameters)
        .await?
        .expect("offset");
    let offset = value.as_i64()?;
    assert_eq!(offset, i64::try_from(ristretto_gc::HEADER_SIZE)?);
    Ok(())
}

#[tokio::test]
async fn test_page_size() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
    let value = page_size(thread, Parameters::default())?.expect("page_size");
    let page_size = value.as_i32()?;
    assert_eq!(
        i64::from(page_size),
        ristretto_types::NativeMemory::PAGE_ALIGNMENT
    );
    Ok(())
}

#[tokio::test]
async fn test_park() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let start_time = std::time::Instant::now();
    let mut parameters = Parameters::default();
    parameters.push_bool(false);
    // Park the thread for 100 milliseconds
    parameters.push_long(100_000_000);
    let result = park(thread, parameters).await?;
    assert_eq!(result, None);
    let elapsed_time = start_time.elapsed();
    assert!(elapsed_time >= Duration::from_millis(100));
    Ok(())
}

#[tokio::test]
async fn test_reallocate_memory_0() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(0); // address
    parameters.push_long(2048); // new size
    let result = reallocate_memory_0(Arc::clone(&thread), parameters)?;
    let addr = result.expect("address").as_i64()?;
    assert!(addr != 0 && addr % 4096 == 0);
    vm.native_memory().write_i32(addr, 0x1234_5678);

    let mut grow_params = Parameters::default();
    grow_params.push_long(addr);
    grow_params.push_long(4096);
    let grown = reallocate_memory_0(Arc::clone(&thread), grow_params)?
        .expect("grown address")
        .as_i64()?;
    assert!(grown != 0 && grown % 4096 == 0);
    assert_eq!(vm.native_memory().read_i32(grown), Some(0x1234_5678));

    let mut free_params = Parameters::default();
    free_params.push_long(grown);
    free_params.push_long(0);
    assert_eq!(
        reallocate_memory_0(thread, free_params)?,
        Some(Value::Long(0))
    );
    Ok(())
}

#[tokio::test]
async fn test_register_natives() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = register_natives(thread, Parameters::default()).await?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_set_memory_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let arr = Reference::from(vec![0i8, 0, 0, 0, 0, 0, 0, 0]);
    let arr_value = Value::new_object(thread.vm()?.garbage_collector(), arr);
    let mut parameters = Parameters::default();
    parameters.push(arr_value.clone());
    parameters.push_long(0); // offset
    parameters.push_long(8); // bytes
    parameters.push_int(0xFF); // value
    let result = set_memory_0(thread, parameters)?;
    assert_eq!(result, None);

    // Verify the array was filled
    let guard = arr_value.as_reference()?;
    if let FlatReference::ByteArray(arr) = &*guard {
        assert!(arr.iter().copied().eq([-1; 8]));
    }
    Ok(())
}

#[tokio::test]
async fn test_should_be_initialized_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // Create a Class object for testing; the class is already initialized
    let string_class = thread.class("java/lang/String").await?;
    let class_object = string_class.to_object(&thread).await?;
    let mut parameters = Parameters::default();
    parameters.push(class_object);
    let result = should_be_initialized_0(thread, parameters).await?;
    // String class is already initialized, so should return false (should NOT be initialized)
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_static_field_base_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let field = create_field(&thread).await?;
    let mut parameters = Parameters::default();
    parameters.push(field);
    let value = static_field_base_0(thread.clone(), parameters)?.expect("object");
    // static_field_base_0 returns the declaring class (clazz field) of the Field
    let string_class = thread.class("java/lang/String").await?;
    let string_class_object = string_class.to_object(&thread).await?;
    assert_eq!(value, string_class_object);
    Ok(())
}

#[tokio::test]
async fn test_static_field_offset_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let owner = thread.class("java/lang/Integer").await?;
    let field = thread
        .try_invoke(
            "java/lang/Class",
            "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
            &[
                owner.to_object(&thread).await?,
                "MAX_VALUE".to_object(&thread).await?,
            ],
        )
        .await?;
    let expected = i64::try_from(owner.field_storage_slot(&owner.static_field("MAX_VALUE")?)?)?;

    let mut parameters = Parameters::default();
    parameters.push(field);
    let value = static_field_offset_0(thread, parameters)
        .await?
        .expect("offset");
    let offset = value.as_i64()?;
    assert_eq!(offset, STATIC_FIELD_OFFSET_MASK | expected);
    Ok(())
}

#[tokio::test]
async fn test_store_fence() -> Result<()> {
    let (_vm, thread) = crate::test::java17_thread().await?;
    let result = store_fence(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_throw_exception() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push(Value::Object(None)); // null throwable
    let result = throw_exception(thread, parameters);
    // Should return an Error::Throwable
    assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    Ok(())
}

#[tokio::test]
async fn test_unaligned_access_0() -> Result<()> {
    let (_vm, thread) = crate::test::java11_thread().await?;
    let result = unaligned_access_0(thread, Parameters::default())?;
    assert_eq!(result, Some(Value::from(false)));
    Ok(())
}

#[tokio::test]
async fn test_unpark() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let mut parameters = Parameters::default();
    parameters.push(Value::Object(None)); // null thread = no-op
    let result = unpark(thread, parameters).await?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_writeback_0() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(0); // null/unmanaged address is a safe no-op
    let result = writeback_0(thread.clone(), parameters)?;
    assert_eq!(result, None);

    let address = vm
        .native_memory()
        .allocate(64)
        .expect("native memory allocation");
    vm.native_memory().write_bytes(address, b"cacheline");
    let mut managed_params = Parameters::default();
    managed_params.push_long(address);
    assert_eq!(writeback_0(thread, managed_params)?, None);
    assert_eq!(vm.native_memory().read_bytes(address, 9), b"cacheline");
    vm.native_memory().free(address);
    Ok(())
}

#[tokio::test]
async fn test_writeback_post_sync_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = writeback_post_sync_0(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_writeback_pre_sync_0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = writeback_pre_sync_0(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_unsafe_rejects_partially_oob_native_memory() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let addr = vm
        .native_memory()
        .allocate(8)
        .expect("native memory allocation");
    vm.native_memory().write_i32(addr, 0x1122_3344);

    // Valid in-bounds read succeeds.
    assert_eq!(
        get_int(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(addr)])
        )
        .await?,
        Some(Value::Int(0x1122_3344))
    );

    // Enable foreign host access as well; partially-OOB managed allocations
    // must STILL be rejected rather than falling through to raw host dereferences.
    vm.native_memory().set_allow_foreign_host_access(true);

    // Partially OOB read/write/CAS spanning bytes 6..10 of an 8-byte allocation.
    assert!(matches!(
        get_int(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(addr + 6)])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        put_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 6),
                Value::Int(0x5566_7788)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr + 6),
                Value::Int(0),
                Value::Int(1)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        set_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr),
                Value::Long(12),
                Value::Int(0x7F)
            ])
        ),
        Err(InternalError(_))
    ));
    assert!(matches!(
        copy_memory_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr),
                Value::Object(None),
                Value::Long(addr),
                Value::Long(12),
            ])
        ),
        Err(InternalError(_))
    ));
    vm.native_memory().free(addr);
    Ok(())
}

#[tokio::test]
async fn test_unsafe_rejects_freed_native_memory() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let addr = vm
        .native_memory()
        .allocate(8)
        .expect("native memory allocation");
    vm.native_memory().write_i32(addr, 0x1122_3344);
    vm.native_memory().set_allow_foreign_host_access(true);
    vm.native_memory().free(addr);

    assert!(matches!(
        get_int(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(addr)])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        put_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr),
                Value::Int(0x0102_0304)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr),
                Value::Int(0x1122_3344),
                Value::Int(0x5566_7788)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        set_memory_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr),
                Value::Long(4),
                Value::Int(0x5A)
            ])
        ),
        Err(InternalError(_))
    ));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn test_unsafe_gates_raw_host_memory_access() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    assert!(!vm.allow_native_memory_access());

    let host_buf = Box::new([0x1122_3344i32, 0x5566_7788i32, 0, 0]);
    let host_addr = i64::try_from(std::ptr::from_ref(host_buf.as_ref()).addr())
        .expect("host pointer fits in i64");

    // Raw host pointer accesses are rejected by default without mutating host memory.
    assert!(matches!(
        get_int(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(host_addr)])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        put_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(host_addr),
                Value::Int(0x7654_3210)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(host_addr),
                Value::Int(0x1122_3344),
                Value::Int(0x7654_3210)
            ])
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        set_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(host_addr),
                Value::Long(4),
                Value::Int(0x2A)
            ])
        ),
        Err(InternalError(_))
    ));
    assert_eq!(host_buf.first().copied(), Some(0x1122_3344));

    // Explicitly opting in enables raw host access.
    vm.native_memory().set_allow_foreign_host_access(true);
    assert!(vm.allow_native_memory_access());
    assert_eq!(
        get_int(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(host_addr)])
        )
        .await?,
        Some(Value::Int(0x1122_3344))
    );
    assert_eq!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(host_addr),
                Value::Int(0x1122_3344),
                Value::Int(0x2233_4455)
            ])
        )
        .await?,
        Some(Value::Int(0x1122_3344))
    );
    assert_eq!(host_buf.first().copied(), Some(0x2233_4455));

    put_int(
        thread,
        Parameters::new(vec![
            Value::Object(None),
            Value::Long(host_addr),
            Value::Int(0x3344_5566),
        ]),
    )
    .await?;
    assert_eq!(host_buf.first().copied(), Some(0x3344_5566));
    drop(host_buf);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies volatile, acquire/release, opaque, and ordered accesses on primitive/reference arrays and unaligned byte views"
)]
async fn test_unsafe_ordered_primitive_and_reference_array_access() -> Result<()> {
    let (vm, thread) = crate::test::java25_thread().await?;
    let gc = vm.garbage_collector();

    // 1. int[] volatile / acquire / release / opaque / sun.misc.Unsafe putOrderedInt
    let int_array = Value::try_new_object(gc, Reference::from(vec![0i32; 4]))?;
    let int_base = i64::from(
        array_base_offset_0(
            thread.clone(),
            Parameters::new(vec![thread.class("[I").await?.to_object(&thread).await?]),
        )?
        .expect("base")
        .as_i32()?,
    );
    let int_scale = i64::from(
        array_index_scale_0(
            thread.clone(),
            Parameters::new(vec![thread.class("[I").await?.to_object(&thread).await?]),
        )
        .await?
        .expect("scale")
        .as_i32()?,
    );
    let idx1 = int_base + int_scale;

    put_int_volatile(
        thread.clone(),
        Parameters::new(vec![int_array.clone(), Value::Long(idx1), Value::Int(111)]),
    )
    .await?;
    assert_eq!(
        get_int_volatile(
            thread.clone(),
            Parameters::new(vec![int_array.clone(), Value::Long(idx1)]),
        )
        .await?,
        Some(Value::Int(111))
    );

    put_int_release(
        thread.clone(),
        Parameters::new(vec![int_array.clone(), Value::Long(idx1), Value::Int(222)]),
    )
    .await?;
    assert_eq!(
        get_int_acquire(
            thread.clone(),
            Parameters::new(vec![int_array.clone(), Value::Long(idx1)]),
        )
        .await?,
        Some(Value::Int(222))
    );

    put_int_opaque(
        thread.clone(),
        Parameters::new(vec![int_array.clone(), Value::Long(idx1), Value::Int(333)]),
    )
    .await?;
    assert_eq!(
        get_int_opaque(
            thread.clone(),
            Parameters::new(vec![int_array.clone(), Value::Long(idx1)]),
        )
        .await?,
        Some(Value::Int(333))
    );

    crate::sun::misc::r#unsafe::put_ordered_int(
        thread.clone(),
        Parameters::new(vec![int_array.clone(), Value::Long(idx1), Value::Int(444)]),
    )
    .await?;
    assert_eq!(
        get_int_volatile(
            thread.clone(),
            Parameters::new(vec![int_array, Value::Long(idx1)]),
        )
        .await?,
        Some(Value::Int(444))
    );

    // 2. byte[] aligned and UNALIGNED volatile/release/acquire 64-bit accesses (no tearing).
    let byte_array = Value::try_new_object(gc, Reference::from(vec![0i8; 24]))?;
    let byte_base = i64::from(
        array_base_offset_0(
            thread.clone(),
            Parameters::new(vec![thread.class("[B").await?.to_object(&thread).await?]),
        )?
        .expect("base")
        .as_i32()?,
    );
    let unaligned_off = byte_base + 3;
    let pattern_a = 0x1122_3344_5566_7788u64.cast_signed();
    put_long_volatile(
        thread.clone(),
        Parameters::new(vec![
            byte_array.clone(),
            Value::Long(unaligned_off),
            Value::Long(pattern_a),
        ]),
    )
    .await?;
    assert_eq!(
        get_long_volatile(
            thread.clone(),
            Parameters::new(vec![byte_array.clone(), Value::Long(unaligned_off)]),
        )
        .await?,
        Some(Value::Long(pattern_a))
    );

    // Concurrent multi-threaded 64-bit volatile writes/reads at an unaligned byte[] offset:
    // must observe only complete pattern_a or pattern_b with zero torn words.
    #[cfg(not(target_family = "wasm"))]
    {
        let pattern_b = 0xAABB_CCDD_EEFF_0011u64.cast_signed();
        let arr_writer = byte_array.clone();
        let arr_reader = byte_array.clone();
        let t_writer = thread.clone();
        let t_reader = thread.clone();
        let writer = tokio::spawn(async move {
            for i in 0..2000 {
                let v = if i % 2 == 0 { pattern_a } else { pattern_b };
                put_long_volatile(
                    t_writer.clone(),
                    Parameters::new(vec![
                        arr_writer.clone(),
                        Value::Long(unaligned_off),
                        Value::Long(v),
                    ]),
                )
                .await?;
            }
            Ok::<_, ristretto_types::Error>(())
        });
        let reader = tokio::spawn(async move {
            for _ in 0..2000 {
                let v = get_long_volatile(
                    t_reader.clone(),
                    Parameters::new(vec![arr_reader.clone(), Value::Long(unaligned_off)]),
                )
                .await?
                .expect("long")
                .as_i64()?;
                assert!(
                    v == pattern_a || v == pattern_b,
                    "torn 64-bit volatile read at unaligned byte[] offset: {v:#x}"
                );
            }
            Ok::<_, ristretto_types::Error>(())
        });
        writer.await.expect("writer join")?;
        reader.await.expect("reader join")?;
    }

    // 3. Object[] volatile / acquire / release / opaque / putOrderedObject.
    let obj_class = thread.class("java/lang/Object").await?;
    let obj_arr_class = thread.class("[Ljava/lang/Object;").await?;
    let elem1 = Value::from_object(gc, Object::new(obj_class.clone())?);
    let elem2 = Value::from_object(gc, Object::new(obj_class)?);
    let obj_array = Value::try_new_object(
        gc,
        Reference::try_from((obj_arr_class.clone(), vec![Value::Object(None); 2]))?,
    )?;
    let ref_base = i64::from(
        array_base_offset_0(
            thread.clone(),
            Parameters::new(vec![obj_arr_class.to_object(&thread).await?]),
        )?
        .expect("base")
        .as_i32()?,
    );
    put_reference_volatile(
        thread.clone(),
        Parameters::new(vec![
            obj_array.clone(),
            Value::Long(ref_base),
            elem1.clone(),
        ]),
    )
    .await?;
    let got1 = get_reference_acquire(
        thread.clone(),
        Parameters::new(vec![obj_array.clone(), Value::Long(ref_base)]),
    )
    .await?
    .expect("ref1");
    assert!(
        matches!((&got1, &elem1), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
    );

    crate::sun::misc::r#unsafe::put_ordered_object(
        thread.clone(),
        Parameters::new(vec![
            obj_array.clone(),
            Value::Long(ref_base),
            elem2.clone(),
        ]),
    )
    .await?;
    let got2 = get_reference_volatile(
        thread,
        Parameters::new(vec![obj_array, Value::Long(ref_base)]),
    )
    .await?
    .expect("ref2");
    assert!(
        matches!((&got2, &elem2), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
    );
    Ok(())
}

#[test]
fn test_reinterpret_and_read_field_as_helpers() {
    use ristretto_classfile::BaseType;

    // Float <-> Int bit reinterpretation
    let f = 3.25f32;
    let f_bits = i32::from_ne_bytes(f.to_ne_bytes());
    assert_eq!(
        reinterpret_field_word(Value::Float(f), BaseType::Int),
        Value::Int(f_bits)
    );
    assert_eq!(
        reinterpret_field_word(Value::Int(f_bits), BaseType::Float),
        Value::Float(f)
    );

    // Double <-> Long bit reinterpretation
    let d = -7.5f64;
    let d_bits = i64::from_ne_bytes(d.to_ne_bytes());
    assert_eq!(
        reinterpret_field_word(Value::Double(d), BaseType::Long),
        Value::Long(d_bits)
    );
    assert_eq!(
        reinterpret_field_word(Value::Long(d_bits), BaseType::Double),
        Value::Double(d)
    );
    assert_eq!(
        reinterpret_field_word(Value::Int(42), BaseType::Int),
        Value::Int(42)
    );

    // read_field_as conversions
    assert_eq!(
        read_field_as(Value::Int(5), Some(BaseType::Boolean)),
        Value::from(true)
    );
    assert_eq!(
        read_field_as(Value::Int(0), Some(BaseType::Boolean)),
        Value::from(false)
    );
    assert_eq!(
        read_field_as(Value::Int(255), Some(BaseType::Byte)),
        Value::from(-1i8)
    );
    assert_eq!(
        read_field_as(Value::Int(0x1_0000 - 2), Some(BaseType::Short)),
        Value::from(-2i16)
    );
    assert_eq!(
        read_field_as(Value::Int(65), Some(BaseType::Char)),
        Value::from(65u16)
    );
    assert_eq!(
        read_field_as(Value::Object(None), Some(BaseType::Long)),
        Value::Long(0)
    );
    assert_eq!(
        read_field_as(Value::Object(None), Some(BaseType::Float)),
        Value::Float(0.0)
    );
    assert_eq!(
        read_field_as(Value::Object(None), Some(BaseType::Double)),
        Value::Double(0.0)
    );
    assert_eq!(
        read_field_as(Value::Object(None), Some(BaseType::Int)),
        Value::Int(0)
    );
    assert_eq!(
        read_field_as(Value::Float(f), Some(BaseType::Int)),
        Value::Int(f_bits)
    );
    assert_eq!(
        read_field_as(Value::Object(None), None),
        Value::Object(None)
    );
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_class_ops_edge_cases_and_anonymous_cp_patches() -> Result<()> {
    use ristretto_classfile::{ClassFile, ConstantPool, JAVA_11};
    use ristretto_classloader::{BorrowedObject, BorrowedValue};

    let (vm, thread) = crate::test::java11_thread().await?;
    let gc = vm.garbage_collector();

    // array_index_scale_0 with non-array class => InternalError
    let obj_cls = thread.class("java/lang/Object").await?;
    let obj_mirror = obj_cls.to_object(&thread).await?;
    assert!(matches!(
        array_index_scale_0(thread.clone(), Parameters::new(vec![obj_mirror.clone()])).await,
        Err(InternalError(_))
    ));

    // ensure_class_initialized_0_fast: wrong args, initialized class
    assert!(ensure_class_initialized_0_fast(&thread, &[])?.is_none());
    let Value::Object(Some(mirror_gc)) = &obj_mirror else {
        return Err(InternalError("expected mirror".into()));
    };
    let fast_init = ensure_class_initialized_0_fast(
        &thread,
        &[
            BorrowedValue::Object(None),
            BorrowedValue::Object(Some(BorrowedObject::from_gc_object(mirror_gc))),
        ],
    )?;
    assert!(fast_init.is_some());

    // object_field_offset_0 on STATIC field => IllegalArgumentException
    let int_cls = thread.class("java/lang/Integer").await?;
    let static_field = thread
        .try_invoke(
            "java/lang/Class",
            "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
            &[
                int_cls.to_object(&thread).await?,
                "MAX_VALUE".to_object(&thread).await?,
            ],
        )
        .await?;
    assert!(matches!(
        object_field_offset_0(thread.clone(), Parameters::new(vec![static_field])).await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    // static_field_offset_0 on INSTANCE field => IllegalArgumentException
    let inst_field = thread
        .try_invoke(
            "java/lang/Class",
            "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
            &[
                int_cls.to_object(&thread).await?,
                "value".to_object(&thread).await?,
            ],
        )
        .await?;
    assert!(matches!(
        static_field_offset_0(thread.clone(), Parameters::new(vec![inst_field])).await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    // define_class_0 with null bytes => NPE
    assert!(matches!(
        define_class_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::NullPointerException(_)
        ))
    ));

    // define_anonymous_class_0 error paths: null host, null bytes, invalid bytes
    assert!(matches!(
        define_anonymous_class_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::NullPointerException(_)
        ))
    ));
    assert!(matches!(
        define_anonymous_class_0(
            thread.clone(),
            Parameters::new(vec![
                obj_mirror.clone(),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::NullPointerException(_)
        ))
    ));
    let bad_bytes = Value::try_new_object(gc, Reference::from(vec![1i8, 2, 3, 4]))?;
    assert!(matches!(
        define_anonymous_class_0(
            thread.clone(),
            Parameters::new(vec![obj_mirror.clone(), bad_bytes, Value::Object(None),]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::ClassFormatError(_)
        ))
    ));

    // Build a valid minimal ClassFile with all patchable CP constant types
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("TestAnonPatch")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let utf8_idx = cp.add_utf8("orig_utf8")?;
    let int_idx = cp.add_integer(1)?;
    let float_idx = cp.add_float(1.0)?;
    let long_idx = cp.add_long(1)?;
    let double_idx = cp.add_double(1.0)?;
    let cls_str_idx = cp.add_class("java/lang/Number")?;
    let cls_mirror_idx = cp.add_class("java/lang/Integer")?;
    let str_idx = cp.add_string("orig_str")?;
    let nat_idx = cp.add_name_and_type("f", "I")?;
    let cf = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        this_class,
        super_class,
        ..Default::default()
    };
    let mut raw_bytes = Vec::new();
    cf.to_bytes(&mut raw_bytes)?;
    let signed_bytes: Vec<i8> = raw_bytes.iter().map(|b| b.cast_signed()).collect();
    let bytes_val = Value::try_new_object(gc, Reference::from(signed_bytes))?;

    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let max_idx = usize::from(nat_idx) + 2;
    let mut patches = vec![Value::Object(None); max_idx];
    let boxed_int = thread
        .object("java/lang/Integer", "I", &[Value::Int(99)])
        .await?;
    let boxed_float = thread
        .object("java/lang/Float", "F", &[Value::Float(2.5)])
        .await?;
    let boxed_long = thread
        .object("java/lang/Long", "J", &[Value::Long(777)])
        .await?;
    let boxed_double = thread
        .object("java/lang/Double", "D", &[Value::Double(4.5)])
        .await?;
    if let Some(slot) = patches.get_mut(usize::from(utf8_idx)) {
        *slot = "patched_utf8".to_object(&thread).await?;
    }
    if let Some(slot) = patches.get_mut(usize::from(int_idx)) {
        *slot = boxed_int;
    }
    if let Some(slot) = patches.get_mut(usize::from(float_idx)) {
        *slot = boxed_float;
    }
    if let Some(slot) = patches.get_mut(usize::from(long_idx)) {
        *slot = boxed_long;
    }
    if let Some(slot) = patches.get_mut(usize::from(double_idx)) {
        *slot = boxed_double;
    }
    if let Some(slot) = patches.get_mut(usize::from(cls_str_idx)) {
        *slot = "java.lang.String".to_object(&thread).await?;
    }
    if let Some(slot) = patches.get_mut(usize::from(cls_mirror_idx)) {
        *slot = thread
            .class("java/lang/Long")
            .await?
            .to_object(&thread)
            .await?;
    }
    if let Some(slot) = patches.get_mut(usize::from(str_idx)) {
        *slot = "live_string".to_object(&thread).await?;
    }
    let patches_val =
        Value::try_new_object(gc, Reference::try_from((obj_arr_cls.clone(), patches))?)?;

    let anon = define_anonymous_class_0(
        thread.clone(),
        Parameters::new(vec![obj_mirror.clone(), bytes_val.clone(), patches_val]),
    )
    .await?;
    assert!(anon.is_some());

    // Unsupported Class CP patch object type => IllegalArgumentException
    let mut bad_cls_patches = vec![Value::Object(None); max_idx];
    if let Some(slot) = bad_cls_patches.get_mut(usize::from(cls_str_idx)) {
        *slot = Value::from_object(gc, Object::new(obj_cls.clone())?);
    }
    let bad_cls_val = Value::try_new_object(
        gc,
        Reference::try_from((obj_arr_cls.clone(), bad_cls_patches))?,
    )?;
    assert!(matches!(
        define_anonymous_class_0(
            thread.clone(),
            Parameters::new(vec![obj_mirror.clone(), bytes_val.clone(), bad_cls_val]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    // Unsupported constant target (NameAndType) => IllegalArgumentException
    let mut bad_target = vec![Value::Object(None); max_idx];
    if let Some(slot) = bad_target.get_mut(usize::from(nat_idx)) {
        *slot = Value::from_object(gc, Object::new(obj_cls.clone())?);
    }
    let bad_target_val =
        Value::try_new_object(gc, Reference::try_from((obj_arr_cls.clone(), bad_target))?)?;
    assert!(matches!(
        define_anonymous_class_0(
            thread.clone(),
            Parameters::new(vec![obj_mirror.clone(), bytes_val.clone(), bad_target_val]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    // OOB constant pool patch index => IllegalArgumentException
    let mut oob_patches = vec![Value::Object(None); max_idx + 20];
    if let Some(slot) = oob_patches.last_mut() {
        *slot = Value::from_object(gc, Object::new(obj_cls)?);
    }
    let oob_val = Value::try_new_object(gc, Reference::try_from((obj_arr_cls, oob_patches))?)?;
    assert!(matches!(
        define_anonymous_class_0(
            thread,
            Parameters::new(vec![obj_mirror, bytes_val, oob_val]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_cas_fast_paths_subword_static_and_error_branches() -> Result<()> {
    use ristretto_classloader::{BorrowedObject, BorrowedValue};

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let byte_arr = Value::try_new_object(gc, Reference::from(vec![0i8; 16]))?;
    let Value::Object(Some(arr_gc)) = &byte_arr else {
        return Err(InternalError("expected byte array".into()));
    };
    let b_arr = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(arr_gc)));
    let r = BorrowedValue::Object(None);

    // Subword async compare_and_exchange_byte & compare_and_exchange_short
    assert_eq!(
        compare_and_exchange_byte(
            thread.clone(),
            Parameters::new(vec![
                byte_arr.clone(),
                Value::Long(0),
                Value::Int(0),
                Value::Int(42),
            ]),
        )
        .await?,
        Some(Value::Int(0))
    );
    assert_eq!(
        compare_and_exchange_short(
            thread.clone(),
            Parameters::new(vec![
                byte_arr.clone(),
                Value::Long(2),
                Value::Int(0),
                Value::Int(1234),
            ]),
        )
        .await?,
        Some(Value::Int(0))
    );
    // Word-spanning short CAS (offset & 3 == 3) => IllegalArgumentException
    assert!(matches!(
        compare_and_exchange_short(
            thread.clone(),
            Parameters::new(vec![
                byte_arr.clone(),
                Value::Long(3),
                Value::Int(0),
                Value::Int(1),
            ]),
        )
        .await,
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));

    // Fast CAS paths: wrong arity, static offset mask, valid operations
    assert!(compare_and_exchange_byte_fast(&thread, &[])?.is_none());
    assert!(compare_and_exchange_long_fast(&thread, &[])?.is_none());
    assert!(compare_and_exchange_reference_fast(&thread, &[])?.is_none());
    assert!(
        compare_and_exchange_byte_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(STATIC_FIELD_OFFSET_MASK),
                BorrowedValue::Int(0),
                BorrowedValue::Int(1),
            ],
        )?
        .is_none()
    );
    assert!(
        compare_and_exchange_long_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(STATIC_FIELD_OFFSET_MASK),
                BorrowedValue::Long(0),
                BorrowedValue::Long(1),
            ],
        )?
        .is_none()
    );
    assert!(
        compare_and_exchange_reference_fast(&thread, &[r, r, BorrowedValue::Long(0), r, r,],)
            .is_err()
    );
    assert!(
        compare_and_exchange_reference_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(STATIC_FIELD_OFFSET_MASK),
                r,
                r,
            ],
        )?
        .is_none()
    );

    assert!(
        compare_and_exchange_byte_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(0),
                BorrowedValue::Int(42),
                BorrowedValue::Int(55)
            ],
        )?
        .is_some()
    );
    assert!(
        compare_and_exchange_short_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(2),
                BorrowedValue::Int(1234),
                BorrowedValue::Int(5678)
            ],
        )?
        .is_some()
    );
    assert!(
        compare_and_exchange_int_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(4),
                BorrowedValue::Int(0),
                BorrowedValue::Int(99)
            ],
        )?
        .is_some()
    );
    assert!(
        compare_and_set_int_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(4),
                BorrowedValue::Int(99),
                BorrowedValue::Int(100)
            ],
        )?
        .is_some()
    );
    assert!(
        compare_and_exchange_long_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(8),
                BorrowedValue::Long(0),
                BorrowedValue::Long(77)
            ],
        )?
        .is_some()
    );
    assert!(
        compare_and_set_long_fast(
            &thread,
            &[
                r,
                b_arr,
                BorrowedValue::Long(8),
                BorrowedValue::Long(77),
                BorrowedValue::Long(88)
            ],
        )?
        .is_some()
    );

    // Invalid target (Object[]) for int/long atomic exchange => InternalError
    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let obj_arr = Value::try_new_object(
        gc,
        Reference::try_from((obj_arr_cls, vec![Value::Object(None); 2]))?,
    )?;
    assert!(matches!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                obj_arr.clone(),
                Value::Long(0),
                Value::Int(0),
                Value::Int(1)
            ]),
        )
        .await,
        Err(InternalError(_))
    ));
    assert!(matches!(
        compare_and_exchange_long(
            thread.clone(),
            Parameters::new(vec![
                obj_arr.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Long(1)
            ]),
        )
        .await,
        Err(InternalError(_))
    ));

    // Reference fast CAS on Object[]
    let Value::Object(Some(obj_arr_gc)) = &obj_arr else {
        return Err(InternalError("expected obj array".into()));
    };
    let b_obj_arr = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(obj_arr_gc)));
    assert!(
        compare_and_exchange_reference_fast(
            &thread,
            &[r, b_obj_arr, BorrowedValue::Long(0), r, r]
        )?
        .is_some()
    );
    assert!(
        compare_and_set_reference_fast(&thread, &[r, b_obj_arr, BorrowedValue::Long(0), r, r])?
            .is_some()
    );

    // Static field CAS (int, long, reference)
    let int_cls = thread.class("java/lang/Integer").await?;
    let int_mirror = int_cls.to_object(&thread).await?;
    let min_slot = i64::try_from(int_cls.field_storage_slot(&int_cls.static_field("MIN_VALUE")?)?)?;
    assert_eq!(
        compare_and_exchange_int(
            thread.clone(),
            Parameters::new(vec![
                int_mirror,
                Value::Long(min_slot | STATIC_FIELD_OFFSET_MASK),
                Value::Int(i32::MIN),
                Value::Int(i32::MIN),
            ]),
        )
        .await?,
        Some(Value::Int(i32::MIN))
    );
    let long_cls = thread.class("java/lang/Long").await?;
    let long_mirror = long_cls.to_object(&thread).await?;
    let lmin_slot =
        i64::try_from(long_cls.field_storage_slot(&long_cls.static_field("MIN_VALUE")?)?)?;
    assert_eq!(
        compare_and_exchange_long(
            thread.clone(),
            Parameters::new(vec![
                long_mirror,
                Value::Long(lmin_slot | STATIC_FIELD_OFFSET_MASK),
                Value::Long(i64::MIN),
                Value::Long(i64::MIN),
            ]),
        )
        .await?,
        Some(Value::Long(i64::MIN))
    );

    // Static reference CAS (e.g., java/lang/Integer.TYPE)
    let type_slot = i64::try_from(int_cls.field_storage_slot(&int_cls.static_field("TYPE")?)?)?;
    let type_val = int_cls.static_value("TYPE")?;
    let int_mirror2 = int_cls.to_object(&thread).await?;
    let _ = compare_and_set_reference(
        thread.clone(),
        Parameters::new(vec![
            int_mirror2,
            Value::Long(type_slot | STATIC_FIELD_OFFSET_MASK),
            type_val.clone(),
            type_val,
        ]),
    )
    .await?;

    // exchange_reference error branches: null base, non-object replacement, non-object expected on
    // Object, Object[], and primitive array
    assert!(
        compare_and_set_reference(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await
        .is_err()
    );
    assert!(
        compare_and_set_reference(
            thread.clone(),
            Parameters::new(vec![
                obj_arr.clone(),
                Value::Long(0),
                Value::Object(None),
                Value::Int(1),
            ]),
        )
        .await
        .is_err()
    );
    // non-object expected on Object[] (valid and OOB), on instance Object (valid & invalid), on byte[]
    let _ = compare_and_exchange_reference(
        thread.clone(),
        Parameters::new(vec![
            obj_arr.clone(),
            Value::Long(0),
            Value::Int(1),
            Value::Object(None),
        ]),
    )
    .await?;
    assert!(
        compare_and_exchange_reference(
            thread.clone(),
            Parameters::new(vec![
                obj_arr,
                Value::Long(i64::try_from(100 * REFERENCE_SIZE)?),
                Value::Int(1),
                Value::Object(None),
            ]),
        )
        .await
        .is_err()
    );
    let holder_cls = thread
        .class("java/util/concurrent/atomic/AtomicReference")
        .await?;
    let ref_off = i64::try_from(holder_cls.object_field_byte_offset("value")?)?;
    let holder = Value::from_object(gc, Object::new(holder_cls)?);
    let _ = compare_and_exchange_reference(
        thread.clone(),
        Parameters::new(vec![
            holder.clone(),
            Value::Long(ref_off),
            Value::Int(1),
            Value::Object(None),
        ]),
    )
    .await?;
    assert!(
        compare_and_exchange_reference(
            thread.clone(),
            Parameters::new(vec![
                holder,
                Value::Long(9999),
                Value::Int(1),
                Value::Object(None),
            ]),
        )
        .await
        .is_err()
    );
    assert!(
        compare_and_exchange_reference(
            thread,
            Parameters::new(vec![
                byte_arr,
                Value::Long(0),
                Value::Int(1),
                Value::Object(None),
            ]),
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_memory_ops_edge_cases() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // allocate_memory_0 negative & 0
    assert!(matches!(
        allocate_memory_0(thread.clone(), Parameters::new(vec![Value::Long(-1)])),
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));
    assert_eq!(
        allocate_memory_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
        Some(Value::Long(0))
    );

    // free_memory_0(0) no-op
    assert_eq!(
        free_memory_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
        None
    );

    // reallocate_memory_0 negative, huge, and valid
    assert!(matches!(
        reallocate_memory_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(-5)])
        ),
        Err(ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_)
        ))
    ));
    assert!(matches!(
        reallocate_memory_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(512 * 1024 * 1024 + 1)])
        ),
        Err(ristretto_types::Error::JavaError(OutOfMemoryError(_)))
    ));
    let addr = allocate_memory_0(thread.clone(), Parameters::new(vec![Value::Long(16)]))?
        .expect("addr")
        .as_i64()?;
    let addr2 = reallocate_memory_0(
        thread.clone(),
        Parameters::new(vec![Value::Long(addr), Value::Long(32)]),
    )?
    .expect("addr2")
    .as_i64()?;

    // copy_memory_0: 0 bytes, array->native, native->array, native->native, non-object bases
    let arr = Value::try_new_object(gc, Reference::from(vec![1i8, 2, 3, 4, 5, 6, 7, 8]))?;
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2),
                Value::Object(None),
                Value::Long(addr2),
                Value::Long(0),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                Value::Object(None),
                Value::Long(addr2),
                Value::Long(8),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2),
                Value::Object(None),
                Value::Long(addr2 + 8),
                Value::Long(8),
            ]),
        )?,
        None
    );
    let dst = Value::try_new_object(gc, Reference::from(vec![0i8; 8]))?;
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2 + 8),
                dst.clone(),
                Value::Long(0),
                Value::Long(8),
            ]),
        )?,
        None
    );
    // Non-object value in array-to-native and native-to-array returns Ok(None)
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(1),
                Value::Long(0),
                Value::Object(None),
                Value::Long(addr2),
                Value::Long(4),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2),
                Value::Int(1),
                Value::Long(0),
                Value::Long(4),
            ]),
        )?,
        None
    );

    // copy_swap_memory_0: invalid element_size, bytes==0, native<->native, native->array,
    // array->native, invalid object types, and OOB errors
    assert!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                dst.clone(),
                Value::Long(0),
                Value::Long(4),
                Value::Long(3),
            ]),
        )
        .is_err()
    );
    assert_eq!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                dst.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Long(4),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2),
                Value::Object(None),
                Value::Long(addr2 + 16),
                Value::Long(8),
                Value::Long(8),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr2),
                dst.clone(),
                Value::Long(0),
                Value::Long(8),
                Value::Long(4),
            ]),
        )?,
        None
    );
    assert_eq!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                Value::Object(None),
                Value::Long(addr2),
                Value::Long(8),
                Value::Long(2),
            ]),
        )?,
        None
    );
    let plain_obj = Value::from_object(gc, Object::new(thread.class("java/lang/Object").await?)?);
    assert!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                plain_obj.clone(),
                Value::Long(0),
                dst.clone(),
                Value::Long(0),
                Value::Long(2),
                Value::Long(2),
            ]),
        )
        .is_err()
    );
    assert!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                plain_obj.clone(),
                Value::Long(0),
                Value::Long(2),
                Value::Long(2),
            ]),
        )
        .is_err()
    );
    // OOB src and dest
    assert!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(6),
                dst.clone(),
                Value::Long(0),
                Value::Long(4),
                Value::Long(2),
            ]),
        )
        .is_err()
    );
    assert!(
        copy_swap_memory_0(
            thread.clone(),
            Parameters::new(vec![
                arr.clone(),
                Value::Long(0),
                dst.clone(),
                Value::Long(6),
                Value::Long(4),
                Value::Long(2),
            ]),
        )
        .is_err()
    );

    // set_memory_0: bytes==0, non-byte object error, OOB error
    assert_eq!(
        set_memory_0(
            thread.clone(),
            Parameters::new(vec![
                dst.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Int(1)
            ]),
        )?,
        None
    );
    assert!(
        set_memory_0(
            thread.clone(),
            Parameters::new(vec![
                plain_obj,
                Value::Long(0),
                Value::Long(1),
                Value::Int(1)
            ]),
        )
        .is_err()
    );
    assert!(
        set_memory_0(
            thread.clone(),
            Parameters::new(vec![dst, Value::Long(6), Value::Long(4), Value::Int(1)]),
        )
        .is_err()
    );

    // get_uncompressed_object: 0, native memory address, raw non-managed address
    assert_eq!(
        get_uncompressed_object(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
        Some(Value::Object(None))
    );
    vm.native_memory().write_i64(addr2, 0);
    assert_eq!(
        get_uncompressed_object(thread.clone(), Parameters::new(vec![Value::Long(addr2)]))?,
        Some(Value::Object(None))
    );
    assert_eq!(
        get_uncompressed_object(thread.clone(), Parameters::new(vec![Value::Long(16)]))?,
        Some(Value::Object(None))
    );

    // writeback_0 (addr == 0 and addr > 0)
    assert_eq!(
        writeback_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
        None
    );
    assert_eq!(
        writeback_0(thread.clone(), Parameters::new(vec![Value::Long(addr2)]))?,
        None
    );
    free_memory_0(thread, Parameters::new(vec![Value::Long(addr2)]))?;
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_system_ops_load_average_park_and_unpark_paths() -> Result<()> {
    use ristretto_classloader::{BorrowedObject, BorrowedValue};
    use std::sync::atomic::Ordering;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Load averages are unavailable on Windows, even for a negative element count.
    assert_eq!(
        get_load_average_0(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Int(3)]),
        )?,
        Some(Value::Int(-1))
    );
    let int_arr = Value::try_new_object(gc, Reference::from(vec![0i32; 3]))?;
    assert_eq!(
        get_load_average_0(
            thread.clone(),
            Parameters::new(vec![int_arr, Value::Int(3)]),
        )?,
        Some(Value::Int(-1))
    );
    let dbl_arr = Value::try_new_object(gc, Reference::from(vec![0.0f64; 3]))?;
    assert_eq!(
        get_load_average_0(
            thread.clone(),
            Parameters::new(vec![dbl_arr, Value::Int(-1)]),
        )?,
        Some(Value::Int(if cfg!(windows) { -1 } else { 0 }))
    );

    // park with negative raw_time => immediate return; with contention monitoring enabled + 1ns timed park
    assert_eq!(
        park(
            thread.clone(),
            Parameters::new(vec![Value::from(false), Value::Long(-5)]),
        )
        .await?,
        None
    );
    vm.metrics()
        .thread_contention_monitoring_enabled
        .store(true, Ordering::Relaxed);
    assert_eq!(
        park(
            thread.clone(),
            Parameters::new(vec![Value::from(false), Value::Long(1)]),
        )
        .await?,
        None
    );
    // Unpark self then park(false, 0) to hit ThreadState::WAITING path without blocking
    thread.unpark();
    assert_eq!(
        park(
            thread.clone(),
            Parameters::new(vec![Value::from(false), Value::Long(0)]),
        )
        .await?,
        None
    );

    // unpark_fast & unpark (async): wrong arity, null, non-thread object, eetop==0, live thread
    assert!(unpark_fast(&thread, &[])?.is_none());
    let r = BorrowedValue::Object(None);
    assert!(unpark_fast(&thread, &[r, r])?.is_some());

    let plain_obj = Value::from_object(gc, Object::new(thread.class("java/lang/Object").await?)?);
    let Value::Object(Some(plain_gc)) = &plain_obj else {
        return Err(InternalError("expected obj".into()));
    };
    assert!(
        unpark_fast(
            &thread,
            &[
                r,
                BorrowedValue::Object(Some(BorrowedObject::from_gc_object(plain_gc)))
            ],
        )?
        .is_none()
    );
    assert_eq!(
        unpark(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
        None
    );
    assert_eq!(
        unpark(thread.clone(), Parameters::new(vec![plain_obj])).await?,
        None
    );

    let thread_cls = thread.class("java/lang/Thread").await?;
    let mut zero_thread = Object::new(thread_cls.clone())?;
    zero_thread.set_value("eetop", Value::Long(0))?;
    let zero_thread_val = Value::from_object(gc, zero_thread);
    let Value::Object(Some(zt_gc)) = &zero_thread_val else {
        return Err(InternalError("expected thread".into()));
    };
    assert!(
        unpark_fast(
            &thread,
            &[
                r,
                BorrowedValue::Object(Some(BorrowedObject::from_gc_object(zt_gc)))
            ],
        )?
        .is_some()
    );
    assert_eq!(
        unpark(thread.clone(), Parameters::new(vec![zero_thread_val])).await?,
        None
    );

    let mut live_thread = Object::new(thread_cls)?;
    live_thread.set_value("eetop", Value::Long(i64::try_from(thread.id())?))?;
    let live_thread_val = Value::from_object(gc, live_thread);
    let Value::Object(Some(lt_gc)) = &live_thread_val else {
        return Err(InternalError("expected live thread".into()));
    };
    let _ = unpark_fast(
        &thread,
        &[
            r,
            BorrowedValue::Object(Some(BorrowedObject::from_gc_object(lt_gc))),
        ],
    )?;
    assert_eq!(
        unpark(thread, Parameters::new(vec![live_thread_val])).await?,
        None
    );
    Ok(())
}
