use crate::Error::{InternalError, InvalidStackValue};
use crate::JavaError::{NegativeArraySizeException, NullPointerException};
use crate::Result;
use crate::flat_fast;
use crate::frame::ExecutionResult::Continue;
use crate::frame::{ExecutionResult, Frame};
use crate::operand_stack::OperandStack;
use crate::thread::Thread;
use ristretto_classfile::BaseType;
use ristretto_classfile::attributes::ArrayType;
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_types::array::{
    ArrayNodeBudget, allocate_null_reference_array_in_async, allocate_primitive_array_in_async,
    validate_multianewarray_dimensions,
};
use std::sync::Arc;

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.newarray>
#[inline]
pub(crate) async fn newarray(
    frame: &Frame,
    stack: &mut OperandStack,
    array_type: &ArrayType,
) -> Result<()> {
    let thread = frame.thread()?;
    let vm = thread.vm()?;
    let count = stack.pop_int()?;
    if count < 0 {
        return Err(NegativeArraySizeException(count.to_string()).into());
    }
    let count = usize::try_from(count)?;
    let collector = vm.garbage_collector();
    let base_type = match array_type {
        ArrayType::Boolean => BaseType::Boolean,
        ArrayType::Byte => BaseType::Byte,
        ArrayType::Char => BaseType::Char,
        ArrayType::Float => BaseType::Float,
        ArrayType::Double => BaseType::Double,
        ArrayType::Short => BaseType::Short,
        ArrayType::Int => BaseType::Int,
        ArrayType::Long => BaseType::Long,
    };
    let array = Value::try_new_object_async(
        collector,
        allocate_primitive_array_in_async(collector, &base_type, count).await?,
    )
    .await?;
    stack.push(array)?;
    Ok(())
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.anewarray>
#[inline]
pub(crate) async fn anewarray(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<ExecutionResult> {
    let thread = frame.thread()?;
    let constant_pool = frame.constant_pool();
    let class_name = constant_pool.try_get_class(index)?;
    let component = super::resolve_symbolic_class(&thread, frame.class(), class_name).await?;
    let class = thread.array_class(&component, 1).await?;
    let count = stack.pop_int()?;
    if count < 0 {
        return Err(NegativeArraySizeException(count.to_string()).into());
    }
    let count = usize::try_from(count)?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    if let Ok(entries) = frame.alloc_refs()
        && !entries.is_invalidated()
        && let Some(entry) = entries.get(index)
        && entry.ref_array().is_none()
        && let Ok(type_id) = class.gc_type_id(gc)
    {
        entry.set_ref_array((type_id, class.clone()));
    }
    let reference = allocate_null_reference_array_in_async(gc, class, count).await?;
    let array = Value::try_new_object_async(gc, reference).await?;
    stack.push(array)?;
    Ok(Continue)
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.arraylength>
#[inline]
pub(crate) fn arraylength(stack: &mut OperandStack) -> Result<()> {
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    let Some(gc) = stack.collector() else {
        return Err(NullPointerException(None).into());
    };
    let Some(length) = flat_fast::array_length(gc, href) else {
        let actual = GcObject::from_heap_ref_rooted(gc, href)
            .map_or_else(|| "<managed>".to_owned(), |o| o.to_string());
        return Err(InvalidStackValue {
            expected: "array".to_string(),
            actual,
        });
    };
    stack.push_int(i32::try_from(length)?)?;
    Ok(())
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.multianewarray>
#[inline]
pub(crate) async fn multianewarray(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
    dimensions: u8,
) -> Result<ExecutionResult> {
    let thread = frame.thread()?;
    let constant_pool = frame.constant_pool();
    let class_name = constant_pool.try_get_class(index)?;
    let class = super::resolve_symbolic_class(&thread, frame.class(), class_name).await?;
    if let Some(base) = class.array_base_class()
        && !base.is_linked()
    {
        let _ = ristretto_types::Thread::resolve_class(&*thread, base, false).await?;
    }

    // Pop dimension sizes from stack (in reverse order), then validate outer-to-inner.
    let mut raw_dimensions = Vec::with_capacity(usize::from(dimensions));
    for _ in 0..dimensions {
        raw_dimensions.push(stack.pop_int()?);
    }
    raw_dimensions.reverse();
    let dimension_sizes = validate_multianewarray_dimensions(&raw_dimensions)?;

    let array = create_multidimensional_array(&thread, class, &dimension_sizes, 0).await?;

    stack.push(array)?;
    Ok(Continue)
}

pub(crate) async fn create_multidimensional_array(
    thread: &Thread,
    class: Arc<Class>,
    dimension_sizes: &[usize],
    depth: usize,
) -> Result<Value> {
    let mut remaining = ArrayNodeBudget::default();
    create_multidimensional_array_with_budget(thread, class, dimension_sizes, depth, &mut remaining)
        .await
}

/// Count nodes across every recursion level, including zero-length children. No
/// parent payload guard spans a poll boundary, and pending parents remain rooted.
async fn create_multidimensional_array_with_budget(
    thread: &Thread,
    class: Arc<Class>,
    dimension_sizes: &[usize],
    depth: usize,
    remaining: &mut ArrayNodeBudget,
) -> Result<Value> {
    remaining.next_node().await;
    let current_size = *dimension_sizes
        .get(depth)
        .ok_or_else(|| InternalError(format!("Invalid array dimension depth: {depth}")))?;

    if depth.checked_add(1) == Some(dimension_sizes.len()) {
        // Only a one-dimensional primitive array needs primitive backing storage.
        // Partially allocated arrays retain their full rank and null inner dimensions.
        let component_type = class.array_component_type();
        if class.name().len() == 2 {
            // Primitive array
            let base_type = BaseType::parse(component_type.chars().next().unwrap_or_default())?;
            let vm = thread.vm()?;
            let collector = vm.garbage_collector();
            let array = Value::try_new_object_async(
                collector,
                allocate_primitive_array_in_async(
                    thread.vm()?.garbage_collector(),
                    &base_type,
                    current_size,
                )
                .await?,
            )
            .await?;
            Ok(array)
        } else {
            // Object array
            let vm = thread.vm()?;
            let reference =
                allocate_null_reference_array_in_async(vm.garbage_collector(), class, current_size)
                    .await?;
            let array = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
            Ok(array)
        }
    } else {
        let component = thread.array_component_class(&class).await?;
        // Charge and root the parent before allocating its children. No managed guard
        // crosses the recursive await or an allocation slow path.
        let vm = thread.vm()?;
        let collector = vm.garbage_collector();
        let reference =
            allocate_null_reference_array_in_async(collector, class, current_size).await?;
        let array = Value::try_new_object_async(collector, reference).await?;
        for index in 0..current_size {
            let child = Box::pin(create_multidimensional_array_with_budget(
                thread,
                component.clone(),
                dimension_sizes,
                depth + 1,
                remaining,
            ))
            .await?;
            let mut reference = array.as_reference_mut()?;
            reference
                .set_array_element(index, child)
                .map_err(|_| InternalError("multidimensional array length changed".to_owned()))?;
        }

        Ok(array)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::JavaError;
    use crate::frame::ExecutionResult::Continue;
    use crate::java_object::JavaObject;
    use ristretto_classfile::attributes::ArrayType;
    use ristretto_classloader::{FlatReference, Reference};
    use std::sync::Arc;

    #[tokio::test]
    async fn test_newarray_async_dispatch_yields_during_large_initialization() -> Result<()> {
        use ristretto_classfile::attributes::Instruction;
        use std::cell::Cell;
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let mut stack = OperandStack::with_max_size(1);
        stack.push_int(1024 * 1024)?;
        let progress = Cell::new(false);
        let allocation = async {
            frame
                .process_async(&mut stack, &Instruction::Newarray(ArrayType::Byte))
                .await?;
            assert!(progress.get(), "large newarray monopolized the executor");
            Ok::<_, crate::Error>(())
        };
        let companion = async {
            progress.set(true);
        };
        let (result, ()) = tokio::join!(allocation, companion);
        result?;
        let value = stack.pop()?;
        assert_eq!(value.as_byte_vec_ref()?.len(), 1024 * 1024);
        Ok(())
    }

    /// Reproduce #940 without allocating gigabytes on a 64-bit test host.
    #[tokio::test]
    async fn test_multianewarray_capacity_overflow() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for component in ["J", "Ljava/lang/Object;"] {
            for dimensions in [&[usize::MAX][..], &[usize::MAX, 1], &[1, usize::MAX]] {
                let class_name = format!("{}{component}", "[".repeat(dimensions.len()));
                let class = thread.class(&class_name).await?;
                let result = create_multidimensional_array(&thread, class, dimensions, 0).await;
                assert!(matches!(
                    result,
                    Err(JavaError(crate::JavaError::OutOfMemoryError(_)))
                ));
            }
        }
        Ok(())
    }

    /// The exact playground reproducer overflows Vec's capacity on wasm32.
    #[cfg(target_pointer_width = "32")]
    #[tokio::test]
    async fn test_newarray_capacity_overflow() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(i32::MAX - 8)?;
        let result = newarray(&frame, stack, &ArrayType::Long).await;
        assert!(matches!(
            result,
            Err(JavaError(crate::JavaError::OutOfMemoryError(_)))
        ));
        // A failed allocation must leave the VM usable.
        stack.push_int(1)?;
        newarray(&frame, stack, &ArrayType::Long).await?;
        assert_eq!(&[0i64], &*stack.pop()?.as_long_vec_ref()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_boolean() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Boolean).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::BooleanArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_byte() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Byte).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::ByteArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_char() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Char).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::CharArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_double() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Double).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::DoubleArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_float() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Float).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::FloatArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_int() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Int).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::IntArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_long() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Long).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::LongArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_newarray_short() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(0)?;
        newarray(&frame, stack, &ArrayType::Short).await?;
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert!(matches!(*reference, FlatReference::ShortArray(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_anewarray() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let stack = &mut OperandStack::with_max_size(1);
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class("java/lang/Object")?;
        stack.push_int(0)?;
        let result = anewarray(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert_eq!("[Ljava/lang/Object;", reference.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_anewarray_large_null_array_preserves_its_last_store() -> Result<()> {
        let (vm, _thread, mut frame) = crate::test::frame().await?;
        let index = Arc::get_mut(frame.class_mut())
            .expect("class")
            .constant_pool_mut()
            .add_class("java/lang/Object")?;
        let mut stack = OperandStack::with_max_size(1);
        stack.push_int(4097)?;
        anewarray(&frame, &mut stack, index).await?;
        let array = stack.pop()?;
        {
            let reference = array.as_reference()?;
            let (_, values) = reference.as_class_vec_ref()?;
            assert_eq!(values.len(), 4097);
            assert!(values.iter().all(|v| matches!(v, Value::Object(None))));
        }
        let gc = vm.garbage_collector();
        let child = Value::new_object(gc, Reference::from(vec![73i8]));
        let Value::Object(Some(handle)) = &child else {
            return Err(InternalError("missing allocated child".to_owned()));
        };
        let witness = handle.downgrade();
        array
            .as_reference_mut()?
            .set_array_element(4096, child)
            .expect("last element");
        gc.collect_full()?;
        assert!(witness.upgrade().is_some());
        drop(array);
        gc.collect_full()?;
        assert!(witness.is_cleared());
        Ok(())
    }

    #[tokio::test]
    async fn test_anewarray_of_arrays() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let stack = &mut OperandStack::with_max_size(1);
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class("[Ljava/lang/Object;")?;
        stack.push_int(0)?;
        let result = anewarray(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert_eq!("[[Ljava/lang/Object;", reference.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_boolean() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Boolean).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_byte() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Byte).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_char() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Char).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_double() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Double).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_float() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Float).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_int() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Int).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_long() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Long).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_short() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(3)?;
        newarray(&frame, stack, &ArrayType::Short).await?;
        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_object() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let stack = &mut OperandStack::with_max_size(1);
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class("java/lang/Object")?;
        stack.push_int(3)?;
        let result = anewarray(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);

        arraylength(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_arraylength_null() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = arraylength(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_arraylength_invalid_type() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let invalid_value = "foo".to_object(&thread).await?;
        stack.push(invalid_value)?;
        let result = arraylength(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "array" && actual == "String(\"foo\")"
        ));
        Ok(())
    }

    async fn test_multianewarray_single_dimension(class_name: &str) -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let stack = &mut OperandStack::with_max_size(1);
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class(class_name)?;
        stack.push_int(0)?;
        let result = multianewarray(&frame, stack, class_index, 1).await?;
        assert_eq!(Continue, result);
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert_eq!(class_name, reference.class_name()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_multianewarray_boolean() -> Result<()> {
        test_multianewarray_single_dimension("[Z").await
    }

    #[tokio::test]
    async fn test_multianewarray_byte() -> Result<()> {
        test_multianewarray_single_dimension("[B").await
    }

    #[tokio::test]
    async fn test_multianewarray_char() -> Result<()> {
        test_multianewarray_single_dimension("[C").await
    }

    #[tokio::test]
    async fn test_multianewarray_short() -> Result<()> {
        test_multianewarray_single_dimension("[S").await
    }

    #[tokio::test]
    async fn test_multianewarray_int() -> Result<()> {
        test_multianewarray_single_dimension("[I").await
    }

    #[tokio::test]
    async fn test_multianewarray_long() -> Result<()> {
        test_multianewarray_single_dimension("[J").await
    }

    #[tokio::test]
    async fn test_multianewarray_float() -> Result<()> {
        test_multianewarray_single_dimension("[F").await
    }

    #[tokio::test]
    async fn test_multianewarray_double() -> Result<()> {
        test_multianewarray_single_dimension("[D").await
    }

    #[tokio::test]
    async fn test_multianewarray_object() -> Result<()> {
        test_multianewarray_single_dimension("[Ljava/lang/Object;").await
    }

    #[tokio::test]
    async fn test_multianewarray_multiple_dimensions() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let stack = &mut OperandStack::with_max_size(5);
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_name = "[[[[[I";
        let class_index = constant_pool.add_class(class_name)?;
        stack.push_int(1)?;
        stack.push_int(2)?;
        stack.push_int(3)?;
        stack.push_int(4)?;
        stack.push_int(5)?;
        let result = multianewarray(&frame, stack, class_index, 5).await?;
        assert_eq!(Continue, result);
        let object = stack.pop()?;
        let reference = object.as_reference()?;
        assert_eq!(class_name, reference.class_name()?);
        Ok(())
    }
}
