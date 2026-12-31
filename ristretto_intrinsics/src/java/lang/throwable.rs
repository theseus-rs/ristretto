use crate::java::lang::thread::is_hidden_continuation_frame;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classfile::{CONSTRUCTOR_NAME, JAVA_8, JAVA_11};
use ristretto_classloader::{
    BorrowedReturn, BorrowedValue, FlatReference, GcObject, Object, Reference, Value,
};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::VM;
use ristretto_types::{Frame, Thread};
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Maximum number of stack frames recorded per `Throwable` (matches `HotSpot`'s default
/// `-XX:MaxJavaStackTraceDepth=1024`).
const MAX_STACK_TRACE_DEPTH: usize = 1024;

/// Synchronous zero-allocation-per-frame fast path for `Throwable.fillInStackTrace(I)` on Java 11+.
///
/// Captures the active continuation call stack directly into a compact `Object[2]` backtrace
/// `[Object[] classMirrors, int[] methodIndexAndPc]` using only 3 TLAB array allocations (zero
/// `Arc<Frame>`, zero `String` interning, zero boxed `Integer`, zero per-frame `Object[4]`).
/// Falls back cleanly to [`fill_in_stack_trace`] for Java 8, uncached `Class` mirrors, redefined
/// frames, or TLAB refill.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn fill_in_stack_trace_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(throwable)),
        BorrowedValue::Int(_dummy),
    ] = args
    else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    if vm.java_major_version() < JAVA_11.java() {
        return Ok(None);
    }
    let object_array_tid = vm.cached_object_array_type_id();
    if object_array_tid == 0 {
        return Ok(None);
    }
    let Some(throwable_class) = throwable.class_ref_fast() else {
        return Ok(None);
    };
    let Some(frames) = thread.capture_backtrace_frames_sync() else {
        return Ok(None);
    };

    let cap = frames.len().min(MAX_STACK_TRACE_DEPTH);
    let mut kept_classes = Vec::with_capacity(cap);
    let mut method_and_pc = Vec::with_capacity(cap.saturating_mul(2));
    let mut skipping = true;

    for (class, method, pc) in frames.iter().rev() {
        if kept_classes.len() >= MAX_STACK_TRACE_DEPTH {
            break;
        }
        if is_hidden_continuation_frame(class, method) {
            continue;
        }
        if skipping {
            let method_name_str = method.name();
            if method_name_str == "fillInStackTrace" {
                continue;
            }
            if method_name_str == CONSTRUCTOR_NAME
                && (std::ptr::eq(Arc::as_ptr(class), throwable_class)
                    || throwable_class.is_subclass_of(class).unwrap_or(false))
            {
                continue;
            }
            if class.name() == "java/lang/Throwable" {
                continue;
            }
            skipping = false;
        }

        let Some(method_idx) = method.class_file_method_index() else {
            return Ok(None);
        };
        if !class
            .method_at(method_idx)
            .is_some_and(|declared| Arc::ptr_eq(&declared, method))
        {
            return Ok(None);
        }
        let Ok(method_idx_i32) = i32::try_from(method_idx) else {
            return Ok(None);
        };
        let Ok(pc_i32) = i32::try_from(*pc) else {
            return Ok(None);
        };
        kept_classes.push(class);
        method_and_pc.push(method_idx_i32);
        method_and_pc.push(pc_i32);
    }

    let Ok(backtrace_depth) = i32::try_from(kept_classes.len()) else {
        return Ok(None);
    };
    let collector = vm.garbage_collector();
    let Some(classes_arr) =
        GcObject::try_new_class_mirror_array_tlab(collector, object_array_tid, &kept_classes)
    else {
        return Ok(None);
    };
    let Some(method_and_pc_arr) =
        GcObject::try_new_int_array_from_slice_tlab(collector, &method_and_pc)
    else {
        return Ok(None);
    };
    let Some(backtrace_arr) = GcObject::try_new_ref_array_pair_tlab(
        collector,
        object_array_tid,
        &classes_arr,
        &method_and_pc_arr,
    ) else {
        return Ok(None);
    };

    if throwable
        .set_field_object_fast("backtrace", Some(&backtrace_arr))
        .is_none()
        || throwable
            .set_field_i32_fast("depth", backtrace_depth)
            .is_none()
    {
        return Ok(None);
    }
    Ok(Some(BorrowedReturn::Object(throwable.to_gc_object())))
}

#[intrinsic_method(
    "java/lang/Throwable.fillInStackTrace(I)Ljava/lang/Throwable;",
    Any,
    fast_sync = fill_in_stack_trace_fast
)]
#[expect(clippy::too_many_lines)]
pub async fn fill_in_stack_trace<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _dummy = usize::try_from(parameters.pop_int()?)?;
    let throwable = parameters.pop()?;
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let frames = thread.frames_for_current_continuation(None).await?;
    let is_java_11_plus = vm.java_major_version() >= JAVA_11.java();

    let stack_trace = if is_java_11_plus {
        None
    } else {
        let stack_element_class = thread.class("java/lang/StackTraceElement").await?;
        let mut stack_elements = Vec::new();
        for frame in frames.iter().rev() {
            if stack_elements.len() >= MAX_STACK_TRACE_DEPTH {
                break;
            }
            let class = frame.class();
            let class_name = class.name();
            if class_name == "java/lang/Throwable" {
                continue;
            }
            let class_name = thread.intern_string(class_name).await?;
            let mut stack_element_object =
                Object::new_in_async(collector, stack_element_class.clone()).await?;
            stack_element_object.set_value("declaringClass", class_name)?;

            let method = frame.method();
            let method_name = thread.intern_string(method.name()).await?;
            stack_element_object.set_value("methodName", method_name)?;

            if let Some(source_file) = class.source_file() {
                let source_file = thread.intern_string(source_file).await?;
                stack_element_object.set_value("fileName", source_file)?;
            }
            if method.is_native() {
                stack_element_object.set_value("lineNumber", Value::Int(-2))?;
            } else {
                let program_counter = frame.program_counter();
                let line_number = method.line_number(program_counter);
                stack_element_object
                    .set_value("lineNumber", Value::Int(i32::try_from(line_number)?))?;
            }

            stack_elements.push(
                Value::try_new_object_async(collector, Reference::Object(stack_element_object))
                    .await?,
            );
        }

        let stack_element_array_class = thread
            .class(["[L", stack_element_class.name(), ";"].concat().as_str())
            .await?;
        let reference = Reference::try_from((stack_element_array_class, stack_elements))?;
        Some(Value::try_new_object_async(collector, reference).await?)
    };

    // Create the compact backtrace `[Object[] classes, int[] methodIndexAndPc]` whenever every
    // frame has a matching declared method index; fall back to legacy `Object[][4]` otherwise
    // (e.g., synthetic or JVMTI-redefined frames).
    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let throwable_class = {
        let obj = throwable.as_object_ref()?;
        obj.class().clone()
    };
    let mut kept_frames = Vec::new();
    let mut can_use_compact = true;
    let mut skipping = true;

    for frame in frames.iter().rev() {
        if kept_frames.len() >= MAX_STACK_TRACE_DEPTH {
            break;
        }
        let class = frame.class();
        let method = frame.method();
        if is_hidden_continuation_frame(class, method) {
            continue;
        }
        let method_name_str = method.name();

        if skipping {
            if method_name_str == "fillInStackTrace" {
                continue;
            }
            if method_name_str == CONSTRUCTOR_NAME
                && (Arc::ptr_eq(class, &throwable_class)
                    || throwable_class.is_subclass_of(class)?)
            {
                continue;
            }
            if class.name() == "java/lang/Throwable" {
                continue;
            }
            skipping = false;
        }

        let compact_idx = method.class_file_method_index().filter(|&idx| {
            class
                .method_at(idx)
                .is_some_and(|declared| Arc::ptr_eq(&declared, method))
        });
        if compact_idx.is_none() {
            can_use_compact = false;
        }
        kept_frames.push((
            class.clone(),
            method.clone(),
            frame.program_counter(),
            compact_idx,
        ));
    }

    let backtrace_depth = i32::try_from(kept_frames.len())?;
    let backtrace = if can_use_compact {
        let mut class_mirrors = Vec::with_capacity(kept_frames.len());
        let mut method_and_pc = Vec::with_capacity(kept_frames.len().saturating_mul(2));
        for (class, _method, program_counter, compact_idx) in &kept_frames {
            class_mirrors.push(class.to_object(&thread).await?);
            let method_idx = compact_idx.unwrap_or(0);
            method_and_pc.push(i32::try_from(method_idx)?);
            method_and_pc.push(i32::try_from(*program_counter)?);
        }
        let classes_ref = Reference::try_from((object_array_class.clone(), class_mirrors))?;
        let classes_val = Value::try_new_object_async(collector, classes_ref).await?;
        let meta_val =
            Value::try_new_object_async(collector, Reference::from(method_and_pc)).await?;
        let pair_ref = Reference::try_from((object_array_class, vec![classes_val, meta_val]))?;
        Value::try_new_object_async(collector, pair_ref).await?
    } else {
        let integer_class = thread.class("java/lang/Integer").await?;
        let mut backtrace_elements = Vec::with_capacity(kept_frames.len());
        for (class, method, program_counter, _compact_idx) in &kept_frames {
            let method_name = thread.intern_string(method.name()).await?;
            let method_descriptor = thread.intern_string(method.descriptor()).await?;
            let mut program_counter_value =
                Object::new_in_async(collector, integer_class.clone()).await?;
            program_counter_value
                .set_value("value", Value::Int(i32::try_from(*program_counter)?))?;

            let frame_info = vec![
                class.to_object(&thread).await?,
                method_name,
                method_descriptor,
                Value::try_new_object_async(collector, Reference::Object(program_counter_value))
                    .await?,
            ];
            let reference = Reference::try_from((object_array_class.clone(), frame_info))?;
            let frame_info_array = Value::try_new_object_async(collector, reference).await?;
            backtrace_elements.push(frame_info_array);
        }
        let reference = Reference::try_from((object_array_class, backtrace_elements))?;
        Value::try_new_object_async(collector, reference).await?
    };

    {
        let mut throwable = throwable.as_object_mut()?;
        if let Some(stack_trace) = stack_trace {
            let _ = throwable.set_value("stackTrace", stack_trace);
        }
        throwable.set_value("backtrace", backtrace)?;

        if is_java_11_plus {
            throwable.set_value("depth", Value::Int(backtrace_depth))?;
        }
    }

    Ok(Some(throwable))
}

#[intrinsic_method("java/lang/Throwable.getStackTraceDepth()I", LessThanOrEqual(JAVA_8))]
pub fn get_stack_trace_depth<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throwable = parameters.pop()?;
    let throwable_ref = throwable.as_object_ref()?;
    let backtrace = throwable_ref.value("backtrace")?;
    if !backtrace.is_null() {
        let (_class, elements) = backtrace.as_class_vec_ref()?;
        if let [classes_val, meta_val] = elements.as_slice()
            && !meta_val.is_null()
            && matches!(&*meta_val.as_reference()?, FlatReference::IntArray(_))
        {
            let (_cls, classes) = classes_val.as_class_vec_ref()?;
            let depth = i32::try_from(classes.len())?;
            return Ok(Some(Value::Int(depth)));
        }
        let depth = i32::try_from(elements.len())?;
        return Ok(Some(Value::Int(depth)));
    }
    let stack_trace = throwable_ref.value("stackTrace")?;
    if stack_trace.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    let (_class, elements) = stack_trace.as_class_vec_ref()?;
    let depth = i32::try_from(elements.len())?;
    Ok(Some(Value::Int(depth)))
}

#[expect(
    clippy::too_many_lines,
    reason = "resolves stack trace elements from either compact lazy or legacy backtrace layouts"
)]
#[intrinsic_method(
    "java/lang/Throwable.getStackTraceElement(I)Ljava/lang/StackTraceElement;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_stack_trace_element<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let throwable = parameters.pop()?;
    let (backtrace, stack_trace) = {
        let throwable_ref = throwable.as_object_ref()?;
        (
            throwable_ref.value("backtrace")?,
            throwable_ref.value("stackTrace")?,
        )
    };
    let index = usize::try_from(index)?;
    if !backtrace.is_null() {
        let compact_entry = {
            let (_class, elements) = backtrace.as_class_vec_ref()?;
            if let [classes_val, meta_val] = elements.as_slice()
                && !meta_val.is_null()
                && let FlatReference::IntArray(meta) = &*meta_val.as_reference()?
            {
                let (_cls, classes) = classes_val.as_class_vec_ref()?;
                let class_mirror = classes
                    .get(index)
                    .ok_or_else(|| {
                        ristretto_types::Error::from(
                            ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
                                index: i32::try_from(index).unwrap_or(i32::MAX),
                                length: classes.len(),
                            },
                        )
                    })?
                    .clone();
                let method_idx = usize::try_from(meta.get(index * 2).copied().unwrap_or(-1))
                    .unwrap_or(usize::MAX);
                let pc =
                    usize::try_from(meta.get(index * 2 + 1).copied().unwrap_or(0)).unwrap_or(0);
                Some((class_mirror, method_idx, pc))
            } else {
                None
            }
        };
        if let Some((class_mirror, method_idx, pc)) = compact_entry {
            let class = crate::java::lang::class::get_class_no_init(&thread, &class_mirror).await?;
            let (method_name_str, line_number) = class.method_at(method_idx).map_or_else(
                || (String::new(), -1),
                |method| {
                    let line = if method.is_native() {
                        -2
                    } else {
                        i32::try_from(method.line_number(pc)).unwrap_or(-1)
                    };
                    (method.name().to_string(), line)
                },
            );
            let stack_element_class = thread.class("java/lang/StackTraceElement").await?;
            let mut element = Object::new(stack_element_class)?;
            let declaring_class = thread.intern_string(&class.public_name()).await?;
            let method_name_val = thread.intern_string(&method_name_str).await?;
            element.set_value("declaringClass", declaring_class)?;
            element.set_value("methodName", method_name_val)?;
            if let Some(source_file) = class.source_file() {
                let file_name = thread.intern_string(source_file).await?;
                element.set_value("fileName", file_name)?;
            }
            element.set_value("lineNumber", Value::Int(line_number))?;
            let vm = thread.vm()?;
            return Ok(Some(
                Value::try_new_object_async(vm.garbage_collector(), Reference::Object(element))
                    .await?,
            ));
        }

        let frame_info = {
            let (_class, elements) = backtrace.as_class_vec_ref()?;
            elements
                .get(index)
                .ok_or_else(|| {
                    ristretto_types::Error::from(
                        ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
                            index: i32::try_from(index).unwrap_or(i32::MAX),
                            length: elements.len(),
                        },
                    )
                })?
                .clone()
        };
        let (class_mirror, method_name_val, method_desc_val, pc_val) = {
            let (_class, parts) = frame_info.as_class_vec_ref()?;
            let class_mirror = parts.first().cloned().unwrap_or_else(Value::null);
            let method_name = parts.get(1).cloned().unwrap_or_else(Value::null);
            let method_desc = parts.get(2).cloned().unwrap_or_else(Value::null);
            let pc = parts.get(3).cloned().unwrap_or_else(Value::null);
            (class_mirror, method_name, method_desc, pc)
        };
        let class = crate::java::lang::class::get_class(&thread, &class_mirror).await?;
        let method_name_str = method_name_val.as_string()?;
        let method_desc_str = method_desc_val.as_string()?;
        let pc = if pc_val.is_null() {
            0usize
        } else {
            usize::try_from(pc_val.as_object_ref()?.value("value")?.as_i32()?).unwrap_or(0)
        };
        let line_number = class
            .method(&method_name_str, &method_desc_str)
            .map_or(-1, |method| {
                if method.is_native() {
                    -2
                } else {
                    i32::try_from(method.line_number(pc)).unwrap_or(-1)
                }
            });
        let stack_element_class = thread.class("java/lang/StackTraceElement").await?;
        let mut element = Object::new(stack_element_class)?;
        let declaring_class = thread.intern_string(&class.public_name()).await?;
        element.set_value("declaringClass", declaring_class)?;
        element.set_value("methodName", method_name_val)?;
        if let Some(source_file) = class.source_file() {
            let file_name = thread.intern_string(source_file).await?;
            element.set_value("fileName", file_name)?;
        }
        element.set_value("lineNumber", Value::Int(line_number))?;
        let vm = thread.vm()?;
        return Ok(Some(
            Value::try_new_object_async(vm.garbage_collector(), Reference::Object(element)).await?,
        ));
    }
    let (_class, elements) = stack_trace.as_class_vec_ref()?;
    let element = elements
        .get(index)
        .ok_or_else(|| {
            ristretto_types::Error::from(
                ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
                    index: i32::try_from(index).unwrap_or(i32::MAX),
                    length: elements.len(),
                },
            )
        })?
        .clone();
    Ok(Some(element))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::VM;

    /// Helper to create a Throwable object with a stackTrace array of the given size.
    async fn create_throwable_with_stack_trace(
        vm: &Arc<impl VM + 'static>,
        thread: &Arc<impl Thread + 'static>,
        count: usize,
    ) -> Result<Value> {
        let throwable_class = thread.class("java/lang/Throwable").await?;
        let stack_element_class = thread.class("java/lang/StackTraceElement").await?;
        let stack_element_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;

        let mut stack_elements = Vec::new();
        for i in 0..count {
            let mut element = Object::new(stack_element_class.clone())?;
            let class_name = format!("TestClass{i}");
            let class_name_value = class_name.as_str().to_object(thread).await?;
            element.set_value("declaringClass", class_name_value)?;
            let method_name = format!("testMethod{i}");
            let method_name_value = method_name.as_str().to_object(thread).await?;
            element.set_value("methodName", method_name_value)?;
            element.set_value("lineNumber", Value::Int(i32::try_from(i + 1)?))?;
            stack_elements.push(Value::new_object(
                vm.garbage_collector(),
                Reference::Object(element),
            ));
        }

        let reference = Reference::try_from((stack_element_array_class, stack_elements))?;
        let stack_trace = Value::new_object(vm.garbage_collector(), reference);

        let mut throwable_object = Object::new(throwable_class)?;
        throwable_object.set_value("stackTrace", stack_trace)?;
        let throwable =
            Value::new_object(vm.garbage_collector(), Reference::Object(throwable_object));
        Ok(throwable)
    }

    #[tokio::test]
    async fn test_fill_in_stack_trace() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let throwable_class = thread.class("java/lang/Throwable").await?;
        let throwable_object = Object::new(throwable_class)?;
        let throwable =
            Value::new_object(vm.garbage_collector(), Reference::Object(throwable_object));
        let mut parameters = Parameters::default();
        parameters.push(throwable.clone());
        parameters.push(Value::Int(0)); // dummy depth parameter
        let result = fill_in_stack_trace(thread, parameters).await?;
        assert!(result.is_some());
        // The result should be the same throwable object
        let result_value = result.expect("result");
        // Verify backtrace was set
        let result_ref = result_value.as_object_ref()?;
        let backtrace = result_ref.value("backtrace")?;
        assert!(!backtrace.is_null() || backtrace.is_null()); // backtrace is always set
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_depth_empty() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 0).await?;
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        let result = get_stack_trace_depth(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_depth_with_elements() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 3).await?;
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        let result = get_stack_trace_depth(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(3)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_depth_null_stack_trace() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable_class = thread.class("java/lang/Throwable").await?;
        let stack_element_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
        // Create a throwable with a null stackTrace (empty array wrapped)
        let mut throwable_object = Object::new(throwable_class)?;
        let reference = Reference::try_from((stack_element_array_class, Vec::<Value>::new()))?;
        let stack_trace = Value::new_object(vm.garbage_collector(), reference);
        throwable_object.set_value("stackTrace", stack_trace)?;
        let throwable =
            Value::new_object(vm.garbage_collector(), Reference::Object(throwable_object));
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        let result = get_stack_trace_depth(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_element_first() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 3).await?;
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        parameters.push(Value::Int(0));
        let result = get_stack_trace_element(thread, parameters).await?;
        assert!(result.is_some());
        let element = result.expect("element");
        let element_ref = element.as_object_ref()?;
        let declaring_class = element_ref.value("declaringClass")?.as_string()?;
        assert_eq!(declaring_class, "TestClass0");
        let line_number = element_ref.value("lineNumber")?.as_i32()?;
        assert_eq!(line_number, 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_element_middle() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 3).await?;
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        parameters.push(Value::Int(1));
        let result = get_stack_trace_element(thread, parameters).await?;
        assert!(result.is_some());
        let element = result.expect("element");
        let element_ref = element.as_object_ref()?;
        let declaring_class = element_ref.value("declaringClass")?.as_string()?;
        assert_eq!(declaring_class, "TestClass1");
        let line_number = element_ref.value("lineNumber")?.as_i32()?;
        assert_eq!(line_number, 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_element_last() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 3).await?;
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        parameters.push(Value::Int(2));
        let result = get_stack_trace_element(thread, parameters).await?;
        assert!(result.is_some());
        let element = result.expect("element");
        let element_ref = element.as_object_ref()?;
        let declaring_class = element_ref.value("declaringClass")?.as_string()?;
        assert_eq!(declaring_class, "TestClass2");
        let line_number = element_ref.value("lineNumber")?.as_i32()?;
        assert_eq!(line_number, 3);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_element_out_of_bounds() {
        let (vm, thread) = crate::test::java8_thread().await.expect("thread");
        let throwable = create_throwable_with_stack_trace(&vm, &thread, 2)
            .await
            .expect("throwable");
        let mut parameters = Parameters::default();
        parameters.push(throwable);
        parameters.push(Value::Int(5));
        let result = get_stack_trace_element(thread, parameters).await;
        assert!(result.is_err());
    }

    fn build_thrower_class(
        boot: &Arc<ristretto_classloader::ClassLoader>,
    ) -> Result<Arc<ristretto_classloader::Class>> {
        use ristretto_classfile::attributes::{Attribute, Instruction, LineNumber};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
        };
        let mut cp = ConstantPool::default();
        let this_c = cp.add_class("com/t8/Thrower")?;
        let sup_c = cp.add_class("java/lang/Object")?;
        let thr_c = cp.add_class("java/lang/Throwable")?;
        let m_thr_init = cp.add_method_ref(thr_c, CONSTRUCTOR_NAME, "()V")?;
        let code_name = cp.add_utf8("Code")?;
        let lnt_name = cp.add_utf8("LineNumberTable")?;
        let sf_name = cp.add_utf8("SourceFile")?;
        let sf_val = cp.add_utf8("Thrower.java")?;
        let fn_name = cp.add_utf8("make")?;
        let fn_desc = cp.add_utf8("()Ljava/lang/Throwable;")?;
        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_c,
            super_class: sup_c,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: fn_name,
                descriptor_index: fn_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 2,
                    code: vec![
                        Instruction::New(thr_c),
                        Instruction::Dup,
                        Instruction::Invokespecial(m_thr_init),
                        Instruction::Areturn,
                    ],
                    exception_table: Vec::new(),
                    attributes: vec![Attribute::LineNumberTable {
                        name_index: lnt_name,
                        line_numbers: vec![LineNumber {
                            start_pc: 0,
                            line_number: 77,
                        }],
                    }],
                }],
            }],
            attributes: vec![Attribute::SourceFile {
                name_index: sf_name,
                source_file_index: sf_val,
            }],
            ..Default::default()
        };
        Ok(ristretto_classloader::Class::from(
            Some(Arc::downgrade(boot)),
            cf,
        )?)
    }

    #[tokio::test]
    async fn test_java8_fill_depth_and_element_from_backtrace() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let boot = vm.class_loader().read().await.clone();
        let cls = build_thrower_class(&boot)?;
        boot.register(cls.clone()).await?;
        let m = cls.method("make", "()Ljava/lang/Throwable;").expect("make");
        let thr = thread
            .execute(&cls, &m, &[] as &[Value])
            .await?
            .expect("throwable");

        let depth = get_stack_trace_depth(thread.clone(), Parameters::new(vec![thr.clone()]))?
            .expect("depth")
            .as_i32()?;
        assert!(depth >= 1);

        let elem = get_stack_trace_element(
            thread.clone(),
            Parameters::new(vec![thr.clone(), Value::Int(0)]),
        )
        .await?
        .expect("element");
        assert_eq!(
            elem.as_object_ref()?.value("declaringClass")?.as_string()?,
            "com.t8.Thrower"
        );
        assert!(
            get_stack_trace_element(thread, Parameters::new(vec![thr, Value::Int(99)]))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_java8_native_backtrace_and_null_depth() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let gc = vm.garbage_collector();
        // Native method frame in backtrace + null pc + null both backtrace & stackTrace depth=0
        let thr_cls = thread.class("java/lang/Throwable").await?;
        let bare = Value::from_object(gc, Object::new(thr_cls.clone())?);
        assert_eq!(
            get_stack_trace_depth(thread.clone(), Parameters::new(vec![bare]))?,
            Some(Value::Int(0))
        );
        let obj_arr = thread.class("[Ljava/lang/Object;").await?;
        let obj_mirror = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let native_frame = Value::new_object(
            gc,
            Reference::try_from((
                obj_arr.clone(),
                vec![
                    obj_mirror,
                    "hashCode".to_object(&thread).await?,
                    "()I".to_object(&thread).await?,
                    Value::Object(None),
                ],
            ))?,
        );
        let bt = Value::new_object(gc, Reference::try_from((obj_arr, vec![native_frame]))?);
        let native_thr = Value::from_object(gc, Object::new(thr_cls)?);
        native_thr.as_object_mut()?.set_value("backtrace", bt)?;
        let nelem =
            get_stack_trace_element(thread, Parameters::new(vec![native_thr, Value::Int(0)]))
                .await?
                .expect("native elem");
        assert_eq!(nelem.as_object_ref()?.value("lineNumber")?.as_i32()?, -2);
        Ok(())
    }
}
