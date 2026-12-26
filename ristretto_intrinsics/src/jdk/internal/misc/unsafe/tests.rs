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
