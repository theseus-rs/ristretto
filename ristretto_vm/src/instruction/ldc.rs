use crate::Error::{InvalidConstant, InvalidConstantIndex};
use crate::Result;
use crate::Thread;
use crate::frame::ExecutionResult::Continue;
use crate::frame::{ExecutionResult, Frame, InstructionResult};
use crate::java_object::JavaObject;
use crate::operand_stack::OperandStack;
use ristretto_classfile::{Constant, attributes::Instruction};
use ristretto_classloader::{Class, Value};
use std::sync::Arc;

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc>
#[inline]
pub(crate) fn ldc(frame: &Frame, stack: &mut OperandStack, index: u8) -> Result<InstructionResult> {
    let index = u16::from(index);
    load_constant(frame, stack, index)
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc_w>
#[inline]
pub(crate) fn ldc_w(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<InstructionResult> {
    load_constant(frame, stack, index)
}

/// Load the constant at the specified index onto the stack.
/// Returns sync result for Integer/Float, async result for String, Class, or a dynamic constant.
///
/// # Errors
///
/// - `InvalidConstantIndex` if the index is out of bounds.
/// - `InvalidConstant` if the constant type is not supported.
#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
fn load_constant(frame: &Frame, stack: &mut OperandStack, index: u16) -> Result<InstructionResult> {
    let constant_pool = frame.constant_pool();
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    match constant {
        Constant::Integer(value) => {
            stack.push(Value::Int(*value))?;
            Ok(InstructionResult::Sync(Continue))
        }
        Constant::Float(value) => {
            stack.push(Value::Float(*value))?;
            Ok(InstructionResult::Sync(Continue))
        }
        Constant::String(_)
        | Constant::Class(_)
        | Constant::MethodType(_)
        | Constant::MethodHandle { .. } => Ok(InstructionResult::Async(Instruction::Ldc_w(index))),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } if !is_category2_dynamic(constant_pool, *name_and_type_index)? => {
            Ok(InstructionResult::Async(Instruction::Ldc_w(index)))
        }
        constant => Err(InvalidConstant {
            expected: "integer|float|string|class|method type|method handle|dynamic".to_string(),
            actual: format!("{constant:?}"),
        }),
    }
}

fn is_category2_dynamic(
    constant_pool: &ristretto_classfile::ConstantPool<'_>,
    name_and_type_index: u16,
) -> Result<bool> {
    let (_, descriptor_index) = constant_pool.try_get_name_and_type(name_and_type_index)?;
    let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
    Ok(matches!(descriptor.as_bytes(), b"J" | b"D"))
}

/// Resolve a reference or a dynamically computed constant.
pub(crate) async fn load_constant_async(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<ExecutionResult> {
    let class_file = frame.class_file_arc();
    let value = resolve_reference_constant_in_class_file(
        &frame.thread()?,
        frame.class(),
        &class_file,
        index,
    )
    .await?;
    if let Value::Object(Some(obj)) = &value
        && matches!(
            class_file.constant_pool.get(index),
            Some(Constant::String(_) | Constant::Class(_))
        )
        && Arc::ptr_eq(&class_file, &frame.class().current_class_file())
        && frame.class().constant_pool_patch(index)?.is_none()
        && let Ok(entries) = frame.alloc_refs()
        && let Some(entry) = entries.get(index)
        && entry.ldc_ref.get().is_none()
    {
        let _ = entry.ldc_ref.set(ristretto_classloader::GcObjectWeak::new(
            obj,
            ristretto_gc::ReferenceKind::Weak,
        ));
    }
    stack.push(value)?;
    Ok(Continue)
}

/// Resolve a reference constant without initializing its target class. Both
/// interpreter and generated requests retain the returned owning value.
pub(crate) async fn resolve_reference_constant(
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    index: u16,
) -> Result<Value> {
    let cf = class.current_class_file();
    resolve_reference_constant_in_class_file(thread, class, &cf, index).await
}

/// Resolve a reference constant from an explicit `ClassFile` (EMCP-safe across redefinition).
pub(crate) async fn resolve_reference_constant_in_class_file(
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
) -> Result<Value> {
    if let Some(patched) = class.constant_pool_patch(index)? {
        return Ok(patched);
    }

    let constant_pool = &class_file.constant_pool;
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    match constant {
        Constant::String(utf8_index) => {
            let utf8_value = constant_pool.try_get_utf8(*utf8_index)?;
            let vm = thread.vm()?;
            let string_pool = vm.string_pool();
            string_pool.intern_java_str(thread, utf8_value).await
        }
        Constant::Class(class_index) => {
            let class_name = constant_pool.try_get_utf8(*class_index)?;
            let class = super::resolve_symbolic_class(thread, class, class_name).await?;
            class.to_object(thread).await
        }
        Constant::MethodType(descriptor_index) => {
            let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
            let descriptor = descriptor.to_str_lossy();
            super::get_method_type(thread, class, &descriptor).await
        }
        Constant::MethodHandle { .. } => {
            super::resolve_method_handle_in_class_file(thread, class, class_file, index).await
        }
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let value = super::resolve_dynamic_constant_in_class_file(
                thread,
                class,
                class_file,
                index,
                &[],
            )
            .await?;
            let (_, descriptor) = constant_pool.try_get_name_and_type(*name_and_type_index)?;
            if constant_pool.try_get_utf8(*descriptor)?.len() == 1 {
                Ok(value.as_object_ref()?.value("value")?)
            } else {
                Ok(value)
            }
        }
        _ => Err(InvalidConstantIndex(index)),
    }
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc2_w>
#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
pub(crate) fn ldc2_w(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<InstructionResult> {
    let constant_pool = frame.constant_pool();
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    let value = match constant {
        Constant::Dynamic {
            name_and_type_index,
            ..
        } if is_category2_dynamic(constant_pool, *name_and_type_index)? => {
            return Ok(InstructionResult::Async(Instruction::Ldc_w(index)));
        }
        Constant::Long(value) => Value::Long(*value),
        Constant::Double(value) => Value::Double(*value),
        constant => {
            return Err(InvalidConstant {
                expected: "long|double|dynamic".to_string(),
                actual: format!("{constant:?}"),
            });
        }
    };
    stack.push(value)?;
    Ok(InstructionResult::Sync(Continue))
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::frame::ExecutionResult;
    use std::sync::Arc;

    /// Helper to resolve `InstructionResult` into `ExecutionResult` for tests.
    async fn resolve_instruction_result(
        result: Result<InstructionResult>,
        frame: &Frame,
        stack: &mut OperandStack,
    ) -> Result<ExecutionResult> {
        match result? {
            InstructionResult::Sync(exec_result) => Ok(exec_result),
            InstructionResult::Async(instruction) => frame.process_async(stack, &instruction).await,
        }
    }

    #[tokio::test]
    async fn test_ldc() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let index = u8::try_from(index)?;
        let process_result =
            resolve_instruction_result(ldc(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc_w() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let process_result =
            resolve_instruction_result(ldc_w(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_constant_integer() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_float() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_float(42.1)?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_string() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_string("foo")?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let object = stack.pop_object()?.expect("object");
        let guard = object.as_reference()?;
        assert_eq!("String(\"foo\")", format!("{guard}"));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_class() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_class("java/lang/Object")?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let object = stack.pop_object()?.expect("object");
        let guard = object.as_reference()?;
        assert_eq!("Class(java.lang.Object)", format!("{guard}"));
        Ok(())
    }

    #[tokio::test]
    async fn test_missing_class_constant_is_linkage_error() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let pool = Arc::get_mut(frame.class_mut())
            .expect("class")
            .constant_pool_mut();
        let index = pool.add_class("MissingLdcTarget")?;
        let mut stack = OperandStack::with_max_size(1);
        let error = load_constant_async(&frame, &mut stack, index).await;
        match error {
            Err(crate::Error::JavaError(crate::JavaError::NoClassDefFoundError(name))) => {
                assert_eq!(name, "MissingLdcTarget");
            }
            Err(crate::Error::Throwable(throwable)) => {
                let object = throwable.as_object_ref()?;
                assert_eq!(object.class().name(), "java/lang/NoClassDefFoundError");
                assert_eq!(
                    object.value("detailMessage")?.as_string()?,
                    "MissingLdcTarget"
                );
            }
            other => panic!("expected NoClassDefFoundError, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_invalid_index() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let result =
            resolve_instruction_result(load_constant(&frame, stack, 42), &frame, stack).await;
        assert!(matches!(result, Err(InvalidConstantIndex(42))));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_invalid_type() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_long(42)?;
        let result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await;
        assert!(matches!(
            result,
            Err(InvalidConstant {
                expected,
                actual
            }) if expected == "integer|float|string|class|method type|method handle|dynamic"
                && actual == "Long(42)"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_long() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_long(42)?;
        ldc2_w(&frame, stack, index)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_double() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_double(42.1)?;
        ldc2_w(&frame, stack, index)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_invalid_index() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let result = ldc2_w(&frame, stack, 42);
        assert!(matches!(result, Err(InvalidConstantIndex(42))));
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_invalid_type() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let result = ldc2_w(&frame, stack, index);
        assert!(matches!(
            result,
            Err(InvalidConstant {
                expected,
                actual
            }) if expected == "long|double|dynamic" && actual == "Integer(42)"
        ));

        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_rejects_category2_dynamic() -> Result<()> {
        for descriptor in ["J", "D"] {
            let (_vm, _thread, mut frame) = crate::test::frame().await?;
            let stack = &mut OperandStack::with_max_size(1);
            let class = frame.class_mut();
            let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
            let index = constant_pool.add_dynamic(0, "wide", descriptor)?;
            let result = load_constant(&frame, stack, index);
            assert!(
                matches!(result, Err(InvalidConstant { .. })),
                "ldc accepted category-2 dynamic constant {descriptor}: {result:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_rejects_category1_dynamic() -> Result<()> {
        for descriptor in ["I", "F", "Ljava/lang/String;"] {
            let (_vm, _thread, mut frame) = crate::test::frame().await?;
            let stack = &mut OperandStack::with_max_size(1);
            let class = frame.class_mut();
            let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
            let index = constant_pool.add_dynamic(0, "narrow", descriptor)?;
            let result = ldc2_w(&frame, stack, index);
            assert!(
                matches!(result, Err(InvalidConstant { .. })),
                "ldc2_w accepted category-1 dynamic constant {descriptor}: {result:?}"
            );
        }
        Ok(())
    }
}
