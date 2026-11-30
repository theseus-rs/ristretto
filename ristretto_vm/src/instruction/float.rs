use crate::Error::InvalidStackValue;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::flat_fast;
use crate::frame::ExecutionResult;
use crate::frame::ExecutionResult::Return;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::{Result, Value};
use ristretto_classloader::{FastArrayAccess, GcObject};
use ristretto_gc::TYPE_ID_FLOAT_ARRAY;

/// # References
///
/// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
#[inline]
pub(crate) fn fconst_0(stack: &mut OperandStack) -> Result<()> {
    stack.push_float(0f32)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
#[inline]
pub(crate) fn fconst_1(stack: &mut OperandStack) -> Result<()> {
    stack.push_float(1f32)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
#[inline]
pub(crate) fn fconst_2(stack: &mut OperandStack) -> Result<()> {
    stack.push_float(2f32)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload)
#[inline]
pub(crate) fn fload(locals: &LocalVariables, stack: &mut OperandStack, index: u8) -> Result<()> {
    let value = locals.get_float(usize::from(index))?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn fload_w(locals: &LocalVariables, stack: &mut OperandStack, index: u16) -> Result<()> {
    let value = locals.get_float(usize::from(index))?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
#[inline]
pub(crate) fn fload_0(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_float(0)?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
#[inline]
pub(crate) fn fload_1(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_float(1)?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
#[inline]
pub(crate) fn fload_2(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_float(2)?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
#[inline]
pub(crate) fn fload_3(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_float(3)?;
    stack.push_float(value)?;
    Ok(())
}

/// # References
///
/// -/// - [JVMS §6.5.fstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore)
#[inline]
pub(crate) fn fstore(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u8,
) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn fstore_w(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u16,
) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
#[inline]
pub(crate) fn fstore_0(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(0, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
#[inline]
pub(crate) fn fstore_1(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(1, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
#[inline]
pub(crate) fn fstore_2(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(2, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
#[inline]
pub(crate) fn fstore_3(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    locals.set_float(3, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.faload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.faload)
#[inline]
pub(crate) fn faload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_prim_elem::<f32>(href, TYPE_ID_FLOAT_ARRAY, index) {
        FastArrayAccess::Ok(value) => {
            stack.push_float(value)?;
            Ok(())
        }
        FastArrayAccess::OutOfBounds { index, length } => {
            Err(ArrayIndexOutOfBoundsException { index, length }.into())
        }
        FastArrayAccess::WrongType => {
            let actual = stack
                .collector()
                .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href))
                .map_or_else(|| "<managed>".to_owned(), |o| o.to_string());
            Err(InvalidStackValue {
                expected: "float array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.fastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fastore)
#[inline]
pub(crate) fn fastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::write_prim_elem::<f32>(href, TYPE_ID_FLOAT_ARRAY, index, value) {
        FastArrayAccess::Ok(()) => Ok(()),
        FastArrayAccess::OutOfBounds { index, length } => {
            Err(ArrayIndexOutOfBoundsException { index, length }.into())
        }
        FastArrayAccess::WrongType => {
            let actual = stack
                .collector()
                .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href))
                .map_or_else(|| "<managed>".to_owned(), |o| o.to_string());
            Err(InvalidStackValue {
                expected: "float array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.fadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fadd)
#[inline]
pub(crate) fn fadd(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    stack.push_float(value1 + value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fsub)
#[inline]
pub(crate) fn fsub(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    stack.push_float(value1 - value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fmul)
#[inline]
pub(crate) fn fmul(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    stack.push_float(value1 * value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fdiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fdiv)
#[inline]
pub(crate) fn fdiv(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    stack.push_float(value1 / value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.frem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.frem)
#[inline]
pub(crate) fn frem(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    stack.push_float(value1 % value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fneg)
#[inline]
pub(crate) fn fneg(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_float()?;
    stack.push_float(-value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fcmp_op)
#[inline]
pub(crate) fn fcmpl(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    let cmp = if f32::is_nan(value1) || f32::is_nan(value2) {
        -1
    } else if value1 > value2 {
        1
    } else if value1 < value2 {
        -1
    } else {
        0
    };
    stack.push_int(cmp)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.fcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fcmp_op)
#[inline]
pub(crate) fn fcmpg(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_float()?;
    let value1 = stack.pop_float()?;
    let cmp = if f32::is_nan(value1) || f32::is_nan(value2) || value1 > value2 {
        1
    } else if value1 < value2 {
        -1
    } else {
        0
    };
    stack.push_int(cmp)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.freturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.freturn)
#[inline]
pub(crate) fn freturn(stack: &mut OperandStack) -> Result<ExecutionResult> {
    let value = stack.pop_float()?;
    Ok(Return(Some(Value::Float(value))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::{InvalidOperand, JavaError};
    use ristretto_classloader::Reference;

    #[test]
    fn test_fconst_0() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        fconst_0(stack)?;
        let value = stack.pop_float()? - 0f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fconst_1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        fconst_1(stack)?;
        let value = stack.pop_float()? - 1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fconst_2() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        fconst_2(stack)?;
        let value = stack.pop_float()? - 2f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_float(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload(&locals, stack, 0)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload_w() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_float(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload_w(&locals, stack, 0)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload_0() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_float(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload_0(&locals, stack)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload_1() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(2);
        locals.set_float(1, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload_1(&locals, stack)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload_2() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(3);
        locals.set_float(2, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload_2(&locals, stack)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fload_3() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(4);
        locals.set_float(3, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        fload_3(&locals, stack)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore(locals, stack, 0)?;
        let value = locals.get_float(0)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore_w(locals, stack, 0)?;
        let value = locals.get_float(0)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore_0() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore_0(locals, stack)?;
        let value = locals.get_float(0)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore_1() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(2);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore_1(locals, stack)?;
        let value = locals.get_float(1)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore_2() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(3);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore_2(locals, stack)?;
        let value = locals.get_float(2)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fstore_3() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(4);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        fstore_3(locals, stack)?;
        let value = locals.get_float(3)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[tokio::test]
    async fn test_faload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        faload(stack)?;
        let value = stack.pop_float()? - 42f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[tokio::test]
    async fn test_faload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = faload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "float array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_faload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = faload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_faload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = faload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_faload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = faload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_fastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_float(42f32)?;
        fastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_fastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_float(42f32)?;
        let result = fastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "float array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_fastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_float(42f32)?;
        let result = fastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_fastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_float(42f32)?;
        let result = fastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_fastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_float(42f32)?;
        let result = fastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[test]
    fn test_fadd() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1f32)?;
        stack.push_float(2f32)?;
        fadd(stack)?;
        let value = stack.pop_float()? - 3f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fadd_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(f32::MAX)?;
        stack.push_float(1f32)?;
        fadd(stack)?;
        let value = stack.pop_float()? - f32::MAX;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fsub() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(2f32)?;
        stack.push_float(1f32)?;
        fsub(stack)?;
        let value = stack.pop_float()? - 1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fsub_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(f32::MIN)?;
        stack.push_float(1f32)?;
        fsub(stack)?;
        let value = stack.pop_float()? - f32::MIN;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fmul() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(2f32)?;
        stack.push_float(3f32)?;
        fmul(stack)?;
        let value = stack.pop_float()? - 6f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fdiv() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(6f32)?;
        stack.push_float(3f32)?;
        fdiv(stack)?;
        let value = stack.pop_float()? - 2f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fdiv_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(0.0)?;
        fdiv(stack)?;
        // IEEE 754: 1.0 / 0.0 should produce positive infinity
        let value = stack.pop_float()?;
        assert!(value.is_infinite() && value.is_sign_positive());
        Ok(())
    }

    #[test]
    fn test_frem() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1f32)?;
        stack.push_float(2f32)?;
        frem(stack)?;
        let value = stack.pop_float()? - 1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_frem_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(0.0)?;
        frem(stack)?;
        // IEEE 754: 1.0 % 0.0 should produce NaN
        let value = stack.pop_float()?;
        assert!(value.is_nan());
        Ok(())
    }

    #[test]
    fn test_fneg() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(1f32)?;
        fneg(stack)?;
        let value = stack.pop_float()? + 1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_fcmpl_equal() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(1.0)?;
        fcmpl(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpl_value1_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(f32::NAN)?;
        fcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpl_value2_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(f32::NAN)?;
        stack.push_float(1.0)?;
        fcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpl_greater_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(2.0)?;
        stack.push_float(1.0)?;
        fcmpl(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpl_less_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(2.0)?;
        fcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpg_equal() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(1.0)?;
        fcmpg(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpg_value1_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(f32::NAN)?;
        fcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpg_value2_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(f32::NAN)?;
        stack.push_float(1.0)?;
        fcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpg_greater_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(2.0)?;
        stack.push_float(1.0)?;
        fcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_fcmpg_less_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_float(1.0)?;
        stack.push_float(2.0)?;
        fcmpg(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_freturn() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        let result = freturn(stack)?;
        assert!(matches!(result, Return(Some(Value::Float(42.1)))));
        Ok(())
    }

    #[test]
    fn test_freturn_invalid_type() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = freturn(stack);
        assert!(matches!(
            result,
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "float" && actual == "Object(null)"
        ));
        Ok(())
    }
}
