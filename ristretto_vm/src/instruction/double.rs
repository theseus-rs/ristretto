use crate::Error::InvalidStackValue;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::flat_fast;
use crate::frame::ExecutionResult;
use crate::frame::ExecutionResult::Return;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::{Result, Value};
use ristretto_classloader::{FastArrayAccess, GcObject};
use ristretto_gc::TYPE_ID_DOUBLE_ARRAY;

/// # References
///
/// - [JVMS §6.5.dconst_d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dconst_d)
#[inline]
pub(crate) fn dconst_0(stack: &mut OperandStack) -> Result<()> {
    stack.push_double(0f64)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dconst_d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dconst_d)
#[inline]
pub(crate) fn dconst_1(stack: &mut OperandStack) -> Result<()> {
    stack.push_double(1f64)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload)
#[inline]
pub(crate) fn dload(locals: &LocalVariables, stack: &mut OperandStack, index: u8) -> Result<()> {
    let value = locals.get_double(usize::from(index))?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn dload_w(locals: &LocalVariables, stack: &mut OperandStack, index: u16) -> Result<()> {
    let value = locals.get_double(usize::from(index))?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
#[inline]
pub(crate) fn dload_0(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_double(0)?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
#[inline]
pub(crate) fn dload_1(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_double(1)?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
#[inline]
pub(crate) fn dload_2(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_double(2)?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
#[inline]
pub(crate) fn dload_3(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_double(3)?;
    stack.push_double(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore)
#[inline]
pub(crate) fn dstore(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u8,
) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn dstore_w(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u16,
) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
#[inline]
pub(crate) fn dstore_0(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(0, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
#[inline]
pub(crate) fn dstore_1(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(1, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
#[inline]
pub(crate) fn dstore_2(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(2, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
#[inline]
pub(crate) fn dstore_3(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    locals.set_double(3, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.daload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.daload)
#[inline]
pub(crate) fn daload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_prim_elem::<f64>(href, TYPE_ID_DOUBLE_ARRAY, index) {
        FastArrayAccess::Ok(value) => {
            stack.push_double(value)?;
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
                expected: "double array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.dastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dastore)
#[inline]
pub(crate) fn dastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::write_prim_elem::<f64>(href, TYPE_ID_DOUBLE_ARRAY, index, value) {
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
                expected: "double array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.dadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dadd)
#[inline]
pub(crate) fn dadd(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    stack.push_double(value1 + value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dsub)
#[inline]
pub(crate) fn dsub(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    stack.push_double(value1 - value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dmul)
#[inline]
pub(crate) fn dmul(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    stack.push_double(value1 * value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ddiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ddiv)
#[inline]
pub(crate) fn ddiv(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    stack.push_double(value1 / value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.drem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.drem)
#[inline]
pub(crate) fn drem(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    stack.push_double(value1 % value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dneg)
#[inline]
pub(crate) fn dneg(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_double()?;
    stack.push_double(-value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.dcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dcmp_op)
#[inline]
pub(crate) fn dcmpl(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    let cmp = if f64::is_nan(value1) || f64::is_nan(value2) {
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
/// - [JVMS §6.5.dcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dcmp_op)
#[inline]
pub(crate) fn dcmpg(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_double()?;
    let value1 = stack.pop_double()?;
    let cmp = if f64::is_nan(value1) || f64::is_nan(value2) || value1 > value2 {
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
/// - [JVMS §6.5.dreturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dreturn)
#[inline]
pub(crate) fn dreturn(stack: &mut OperandStack) -> Result<ExecutionResult> {
    let value = stack.pop_double()?;
    Ok(Return(Some(Value::Double(value))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::{InvalidOperand, JavaError};
    use ristretto_classloader::Reference;

    #[test]
    fn test_dconst_0() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        dconst_0(stack)?;
        let value = stack.pop_double()? - 0f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dconst_1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        dconst_1(stack)?;
        let value = stack.pop_double()? - 1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_double(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload(&locals, stack, 0)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload_w() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_double(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload_w(&locals, stack, 0)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload_0() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_double(0, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload_0(&locals, stack)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload_1() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(2);
        locals.set_double(1, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload_1(&locals, stack)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload_2() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(3);
        locals.set_double(2, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload_2(&locals, stack)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dload_3() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(4);
        locals.set_double(3, 42.1)?;
        let stack = &mut OperandStack::with_max_size(1);
        dload_3(&locals, stack)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore(locals, stack, 0)?;
        let value = locals.get_double(0)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore_w(locals, stack, 0)?;
        let value = locals.get_double(0)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore_0() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore_0(locals, stack)?;
        let value = locals.get_double(0)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore_1() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(2);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore_1(locals, stack)?;
        let value = locals.get_double(1)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore_2() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(3);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore_2(locals, stack)?;
        let value = locals.get_double(2)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dstore_3() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(4);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        dstore_3(locals, stack)?;
        let value = locals.get_double(3)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[tokio::test]
    async fn test_daload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        daload(stack)?;
        let value = stack.pop_double()? - 42f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[tokio::test]
    async fn test_daload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = daload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "double array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_daload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = daload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_daload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = daload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_daload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = daload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_dastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_double(42f64)?;
        dastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_dastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_double(42f64)?;
        let result = dastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "double array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_dastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_double(42f64)?;
        let result = dastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_dastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3f64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_double(42f64)?;
        let result = dastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_dastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_double(42f64)?;
        let result = dastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[test]
    fn test_dadd() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1f64)?;
        stack.push_double(2f64)?;
        dadd(stack)?;
        let value = stack.pop_double()? - 3f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dadd_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(f64::MAX)?;
        stack.push_double(1f64)?;
        dadd(stack)?;
        let value = stack.pop_double()? - f64::MAX;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dsub() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(2f64)?;
        stack.push_double(1f64)?;
        dsub(stack)?;
        let value = stack.pop_double()? - 1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dsub_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(f64::MIN)?;
        stack.push_double(1f64)?;
        dsub(stack)?;
        let value = stack.pop_double()? - f64::MIN;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dmul() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(2f64)?;
        stack.push_double(3f64)?;
        dmul(stack)?;
        let value = stack.pop_double()? - 6f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_ddiv() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(6f64)?;
        stack.push_double(3f64)?;
        ddiv(stack)?;
        let value = stack.pop_double()? - 2f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_ddiv_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(0.0)?;
        ddiv(stack)?;
        // IEEE 754: 1.0 / 0.0 should produce positive infinity
        let value = stack.pop_double()?;
        assert!(value.is_infinite() && value.is_sign_positive());
        Ok(())
    }

    #[test]
    fn test_drem() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1f64)?;
        stack.push_double(2f64)?;
        drem(stack)?;
        let value = stack.pop_double()? - 1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_drem_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(0.0)?;
        drem(stack)?;
        // IEEE 754: 1.0 % 0.0 should produce NaN
        let value = stack.pop_double()?;
        assert!(value.is_nan());
        Ok(())
    }

    #[test]
    fn test_dneg() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1f64)?;
        dneg(stack)?;
        let value = stack.pop_double()? + 1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_dcmpl_equal() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(1.0)?;
        dcmpl(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpl_value1_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(f64::NAN)?;
        dcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpl_value2_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(f64::NAN)?;
        stack.push_double(1.0)?;
        dcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpl_greater_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(2.0)?;
        stack.push_double(1.0)?;
        dcmpl(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpl_less_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(2.0)?;
        dcmpl(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpg_equal() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(1.0)?;
        dcmpg(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpg_value1_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(f64::NAN)?;
        dcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpg_value2_nan() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(f64::NAN)?;
        stack.push_double(1.0)?;
        dcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpg_greater_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(2.0)?;
        stack.push_double(1.0)?;
        dcmpg(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dcmpg_less_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_double(1.0)?;
        stack.push_double(2.0)?;
        dcmpg(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_dreturn() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_double(42.1)?;
        let result = dreturn(stack)?;
        assert!(matches!(result, Return(Some(Value::Double(42.1)))));
        Ok(())
    }

    #[test]
    fn test_dreturn_invalid_type() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = dreturn(stack);
        assert!(matches!(
            result,
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "double" && actual == "Object(null)"
        ));
        Ok(())
    }
}
