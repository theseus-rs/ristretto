use super::allocation::{ArrayKind, allocate_array_dimensions, create_multi_dimensional_array};
use super::*;
use ristretto_classfile::BaseType;
use ristretto_classloader::{FlatReference, Reference, Value};
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaObject, Parameters, Thread, VM};
use std::sync::Arc;

#[tokio::test]
async fn test_multi_array_empty_and_reference_dimensions() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    for (component, dimensions, descriptor, length) in [
        ("int", vec![0, 3], "[[I", 0),
        ("java/lang/Object", vec![2], "[Ljava/lang/Object;", 2),
    ] {
        let component = thread.class(component).await?;
        let reference = create_multi_dimensional_array(&*thread, &component, &dimensions).await?;
        let guard = reference.as_reference()?;
        let FlatReference::Array(array) = &*guard else {
            panic!("expected reference array");
        };
        assert_eq!(array.class.name(), descriptor);
        assert_eq!(array.len(), length);
        assert!(
            array
                .to_vec()
                .iter()
                .all(|value| matches!(value, Value::Object(None)))
        );
    }
    Ok(())
}

#[tokio::test]
async fn reflective_empty_children_yield_and_remain_reachable_from_parent() -> Result<()> {
    use std::future::Future;
    let (vm, thread) = crate::test::thread().await?;
    let class = thread.class("[[I").await?;
    let levels = [
        (129, ArrayKind::Reference(class)),
        (0, ArrayKind::Primitive(BaseType::Int)),
    ];
    let gc = vm.garbage_collector();
    let mut future = Box::pin(allocate_array_dimensions(gc, &levels));
    let mut pending = 0;
    let array = std::future::poll_fn(|cx| {
        let result = future.as_mut().poll(cx);
        pending += usize::from(result.is_pending());
        result
    })
    .await?;
    assert!(pending >= 2, "130 array nodes must cross two work budgets");
    let witness = {
        let guard = array.as_reference()?;
        let (_, values) = guard.as_class_vec_ref()?;
        assert_eq!(values.len(), 129);
        let Some(Value::Object(Some(last))) = values.last() else {
            return Err(InternalError("missing final child".to_owned()));
        };
        last.downgrade()
    };
    gc.collect_full()?;
    assert!(witness.upgrade().is_some());
    drop(array);
    gc.collect_full()?;
    assert!(witness.is_cleared());
    Ok(())
}

#[tokio::test]
async fn test_multi_array_capacity_overflow() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let array = thread.class("[Ljava/lang/Object;").await?;
    let outer = thread.class("[[Ljava/lang/Object;").await?;
    for levels in [
        vec![(usize::MAX, ArrayKind::Primitive(BaseType::Long))],
        vec![(usize::MAX, ArrayKind::Reference(Arc::clone(&array)))],
        vec![
            (1, ArrayKind::Reference(outer)),
            (usize::MAX, ArrayKind::Reference(array)),
        ],
    ] {
        assert!(matches!(
            allocate_array_dimensions(vm.garbage_collector(), &levels).await,
            Err(ristretto_types::Error::JavaError(
                ristretto_types::JavaError::OutOfMemoryError(_)
            ))
        ));
    }
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_null_class() -> Result<()> {
    let (vm, thread) = crate::test::thread().await.expect("thread");
    let dimensions = Value::new_object(vm.garbage_collector(), Reference::from(vec![1]));
    let parameters = Parameters::new(vec![Value::Object(None), dimensions]);
    let result = multi_new_array(thread.clone(), parameters).await;
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_empty_dimensions() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(Vec::<i32>::new()),
    );
    let parameters = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), parameters).await;
    assert!(matches!(
        result,
        Err(ristretto_types::Error::JavaError(IllegalArgumentException(
            _
        )))
    ));
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_one_dimension() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![5i32]),
    );
    let parameters = Parameters::new(vec![class_object, dimensions]);

    let array = multi_new_array(thread.clone(), parameters)
        .await?
        .expect("array");
    let array = array.as_int_vec_ref()?;
    assert_eq!(*array, [0; 5]);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_two_dimensions() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32, 4i32]),
    );
    let parameters = Parameters::new(vec![class_object, dimensions]);

    let array = multi_new_array(thread.clone(), parameters)
        .await?
        .expect("array");
    let reference = array.as_reference()?;
    let (_outer_class, outer_array) = reference.as_class_vec_ref()?;
    assert_eq!(outer_array.len(), 3);
    for i in 0..3 {
        let value = outer_array.get(i).expect("inner array");
        let inner_array = value.as_int_vec_ref()?;
        assert_eq!(inner_array.len(), 4);
        for j in 0..4 {
            assert_eq!(inner_array.get(j), Some(&0i32));
        }
    }
    Ok(())
}

#[tokio::test]
async fn test_new_array_boolean() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("boolean").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(3)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_new_array_byte() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("byte").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(2)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 2);
    Ok(())
}

#[tokio::test]
async fn test_new_array_char() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("char").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(4)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 4);
    Ok(())
}

#[tokio::test]
async fn test_new_array_short() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("short").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(5)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 5);
    Ok(())
}

#[tokio::test]
async fn test_new_array_int() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(6)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 6);
    Ok(())
}

#[tokio::test]
async fn test_new_array_long() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("long").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(7)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 7);
    Ok(())
}

#[tokio::test]
async fn test_new_array_float() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("float").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(8)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 8);
    Ok(())
}

#[tokio::test]
async fn test_new_array_double() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("double").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(9)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 9);
    Ok(())
}

#[tokio::test]
async fn test_new_array_zero_length() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(0)]);
    let result = new_array(thread.clone(), params).await?.expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 0);
    Ok(())
}

#[tokio::test]
async fn test_new_array_negative_size() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let params = Parameters::new(vec![class_object, Value::Int(-1)]);
    let result = new_array(thread, params).await;
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn test_new_array_null_class() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(5)]);
    let result = new_array(thread, params).await;
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_negative_dimension() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("int").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![-1i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread, params).await;
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_boolean() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("boolean").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_byte() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("byte").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_char() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("char").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_short() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("short").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_long() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("long").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_float() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("float").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_double() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let class = thread.class("double").await?;
    let class_object = class.to_object(&thread).await?;
    let dimensions = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![3i32]),
    );
    let params = Parameters::new(vec![class_object, dimensions]);
    let result = multi_new_array(thread.clone(), params)
        .await?
        .expect("array");
    let len_params = Parameters::new(vec![result]);
    let len = get_length(thread, len_params)?.expect("length");
    assert_eq!(len.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_multi_new_array_void_middle_zero_and_empty_levels() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;

    // void component fails for both multi_new_array and new_array
    let void_class = thread.class("void").await?;
    let void_obj = void_class.to_object(&thread).await?;
    assert!(
        create_multi_dimensional_array(&*thread, &void_class, &[1])
            .await
            .is_err()
    );
    assert!(
        new_array(
            thread.clone(),
            Parameters::new(vec![void_obj, Value::Int(1)])
        )
        .await
        .is_err()
    );

    // Dimensions exceeding 255 fail
    let int_class = thread.class("int").await?;
    let too_many_dims = vec![1i32; 256];
    assert!(
        create_multi_dimensional_array(&*thread, &int_class, &too_many_dims)
            .await
            .is_err()
    );

    // Middle zero dimension stops recursion at that depth
    let middle_zero = create_multi_dimensional_array(&*thread, &int_class, &[2, 0, 3]).await?;
    let len = get_length(thread, Parameters::new(vec![middle_zero]))?.expect("len");
    assert_eq!(len.as_i32()?, 2);

    // Direct call with empty levels hits Missing array dimension error
    assert!(
        allocate_array_dimensions(vm.garbage_collector(), &[])
            .await
            .is_err()
    );
    Ok(())
}
