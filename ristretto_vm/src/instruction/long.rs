use crate::Error::InvalidStackValue;
use crate::JavaError::ArithmeticException;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::flat_fast;
use crate::frame::ExecutionResult;
use crate::frame::ExecutionResult::Return;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::{Result, Value};
use ristretto_classloader::{FastArrayAccess, GcObject};
use ristretto_gc::TYPE_ID_LONG_ARRAY;
use std::cmp::Ordering;

/// # References
///
/// - [JVMS §6.5.lconst_l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lconst_l)
#[inline]
pub(crate) fn lconst_0(stack: &mut OperandStack) -> Result<()> {
    stack.push_long(0)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lconst_l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lconst_l)
#[inline]
pub(crate) fn lconst_1(stack: &mut OperandStack) -> Result<()> {
    stack.push_long(1)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload)
#[inline]
pub(crate) fn lload(locals: &LocalVariables, stack: &mut OperandStack, index: u8) -> Result<()> {
    let value = locals.get_long(usize::from(index))?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn lload_w(locals: &LocalVariables, stack: &mut OperandStack, index: u16) -> Result<()> {
    let value = locals.get_long(usize::from(index))?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
#[inline]
pub(crate) fn lload_0(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_long(0)?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
#[inline]
pub(crate) fn lload_1(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_long(1)?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
#[inline]
pub(crate) fn lload_2(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_long(2)?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
#[inline]
pub(crate) fn lload_3(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_long(3)?;
    stack.push_long(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore)
#[inline]
pub(crate) fn lstore(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u8,
) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn lstore_w(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u16,
) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
#[inline]
pub(crate) fn lstore_0(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(0, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
#[inline]
pub(crate) fn lstore_1(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(1, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
#[inline]
pub(crate) fn lstore_2(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(2, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
#[inline]
pub(crate) fn lstore_3(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    locals.set_long(3, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.laload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.laload)
#[inline]
pub(crate) fn laload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index) {
        FastArrayAccess::Ok(value) => {
            stack.push_long(value)?;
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
                expected: "long array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.lastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lastore)
#[inline]
pub(crate) fn lastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::write_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index, value) {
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
                expected: "long array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.ladd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ladd)
#[inline]
pub(crate) fn ladd(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(i64::wrapping_add(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lsub)
#[inline]
pub(crate) fn lsub(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(i64::wrapping_sub(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lmul)
#[inline]
pub(crate) fn lmul(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(i64::wrapping_mul(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ldiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldiv)
#[inline]
pub(crate) fn ldiv(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;

    if value2 == 0 {
        return Err(ArithmeticException("/ by zero".to_string()).into());
    }

    stack.push_long(value1.wrapping_div(value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lrem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lrem)
#[inline]
pub(crate) fn lrem(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;

    if value2 == 0 {
        return Err(ArithmeticException("/ by zero".to_string()).into());
    }

    stack.push_long(value1.wrapping_rem(value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lneg)
#[inline]
pub(crate) fn lneg(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_long()?;
    stack.push_long(value.wrapping_neg())?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lshl](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lshl)
#[inline]
pub(crate) fn lshl(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_long()?;
    stack.push_long(value1 << (value2 & 0x3f))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lshr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lshr)
#[inline]
pub(crate) fn lshr(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_long()?;
    stack.push_long(value1 >> (value2 & 0x3f))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lushr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lushr)
#[inline]
pub(crate) fn lushr(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_long()?;
    #[expect(clippy::cast_sign_loss)]
    let value1 = value1 as u64;
    let result = value1 >> (value2 & 0x3f);
    let result: i64 = zerocopy::transmute!(result);
    stack.push_long(result)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.land](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.land)
#[inline]
pub(crate) fn land(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(value1 & value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lor)
#[inline]
pub(crate) fn lor(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(value1 | value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lxor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lxor)
#[inline]
pub(crate) fn lxor(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    stack.push_long(value1 ^ value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lcmp](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lcmp)
#[inline]
pub(crate) fn lcmp(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_long()?;
    let value1 = stack.pop_long()?;
    let cmp = match value1.cmp(&value2) {
        Ordering::Greater => 1,
        Ordering::Less => -1,
        Ordering::Equal => 0,
    };
    stack.push_int(cmp)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.lreturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lreturn)
#[inline]
pub(crate) fn lreturn(stack: &mut OperandStack) -> Result<ExecutionResult> {
    let value = stack.pop_long()?;
    Ok(Return(Some(Value::Long(value))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::{InvalidOperand, JavaError};
    use crate::JavaError::ArithmeticException;
    use ristretto_classloader::Reference;

    #[test]
    fn test_lconst_0() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        lconst_0(stack)?;
        assert_eq!(0, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lconst_1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        lconst_1(stack)?;
        assert_eq!(1, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_long(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload(&locals, stack, 0)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload_w() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_long(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload_w(&locals, stack, 0)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload_0() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_long(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload_0(&locals, stack)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload_1() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(2);
        locals.set_long(1, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload_1(&locals, stack)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload_2() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(3);
        locals.set_long(2, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload_2(&locals, stack)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lload_3() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(4);
        locals.set_long(3, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        lload_3(&locals, stack)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lstore() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore(locals, stack, 0)?;
        assert_eq!(42, locals.get_long(0)?);
        Ok(())
    }

    #[test]
    fn test_lstore_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore_w(locals, stack, 0)?;
        assert_eq!(42, locals.get_long(0)?);
        Ok(())
    }

    #[test]
    fn test_lstore_0() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore_0(locals, stack)?;
        assert_eq!(42, locals.get_long(0)?);
        Ok(())
    }

    #[test]
    fn test_lstore_1() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(2);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore_1(locals, stack)?;
        assert_eq!(42, locals.get_long(1)?);
        Ok(())
    }

    #[test]
    fn test_lstore_2() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(3);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore_2(locals, stack)?;
        assert_eq!(42, locals.get_long(2)?);
        Ok(())
    }

    #[test]
    fn test_lstore_3() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(4);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        lstore_3(locals, stack)?;
        assert_eq!(42, locals.get_long(3)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_laload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        laload(stack)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_laload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = laload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "long array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_laload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = laload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_laload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = laload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_laload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = laload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_lastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_long(42)?;
        lastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_lastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_long(42)?;
        let result = lastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "long array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_lastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_long(42)?;
        let result = lastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_lastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i64]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_long(42)?;
        let result = lastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_lastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_long(42)?;
        let result = lastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[test]
    fn test_ladd() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(2)?;
        ladd(stack)?;
        assert_eq!(3, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_ladd_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(i64::MAX)?;
        stack.push_long(1)?;
        ladd(stack)?;
        assert_eq!(i64::MIN, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lsub() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(1)?;
        lsub(stack)?;
        assert_eq!(1, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lsub_underflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(i64::MIN)?;
        stack.push_long(1)?;
        lsub(stack)?;
        assert_eq!(i64::MAX, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lmul() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(3)?;
        lmul(stack)?;
        assert_eq!(6, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_ldiv() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(6)?;
        stack.push_long(3)?;
        ldiv(stack)?;
        assert_eq!(2, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_ldiv_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(0)?;
        let result = ldiv(stack);
        assert!(matches!(result, Err(JavaError(ArithmeticException(_)))));
        Ok(())
    }

    #[test]
    fn test_lrem() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(2)?;
        lrem(stack)?;
        assert_eq!(1, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lrem_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(0)?;
        let result = lrem(stack);
        assert!(matches!(result, Err(JavaError(ArithmeticException(_)))));
        Ok(())
    }

    #[test]
    fn test_lneg() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(1)?;
        lneg(stack)?;
        assert_eq!(-1, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lneg_minimum() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(i64::MIN)?;
        lneg(stack)?;
        assert_eq!(i64::MIN, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lshl() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(4)?;
        stack.push_int(1)?;
        lshl(stack)?;
        assert_eq!(8, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lshr() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(4)?;
        stack.push_int(1)?;
        lshr(stack)?;
        assert_eq!(2, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lushr() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(4)?;
        stack.push_int(1)?;
        lushr(stack)?;
        assert_eq!(2, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lushr_mask() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(57_558_190_860)?;
        stack.push_int(32)?;
        lushr(stack)?;
        assert_eq!(13, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lushr_negative_value1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(-1)?;
        stack.push_int(60)?;
        lushr(stack)?;
        assert_eq!(15, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_land() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(3)?;
        land(stack)?;
        assert_eq!(2, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lor() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(4)?;
        lor(stack)?;
        assert_eq!(6, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lxor() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(3)?;
        lxor(stack)?;
        assert_eq!(1, stack.pop_long()?);
        Ok(())
    }

    #[test]
    fn test_lcmp_equal() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(1)?;
        lcmp(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_lcmp_greater_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(2)?;
        stack.push_long(1)?;
        lcmp(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_lcmp_less_than() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_long(1)?;
        stack.push_long(2)?;
        lcmp(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_lreturn() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_long(42)?;
        let result = lreturn(stack)?;
        assert!(matches!(result, Return(Some(Value::Long(42)))));
        Ok(())
    }

    #[test]
    fn test_lreturn_invalid_type() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = lreturn(stack);
        assert!(matches!(
            result,
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "long" && actual == "Object(null)"
        ));
        Ok(())
    }
}
