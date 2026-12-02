use crate::Error::InvalidStackValue;
use crate::JavaError::ArithmeticException;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::flat_fast;
use crate::frame::ExecutionResult;
use crate::frame::ExecutionResult::Return;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::{Result, Value};
use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{FastArrayAccess, GcObject};
use ristretto_gc::TYPE_ID_INT_ARRAY;

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_m1(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(-1)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_0(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(0)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_1(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(1)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_2(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_3(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(3)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_4(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(4)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
#[inline]
pub(crate) fn iconst_5(stack: &mut OperandStack) -> Result<()> {
    stack.push_int(5)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload)
#[inline]
pub(crate) fn iload(locals: &LocalVariables, stack: &mut OperandStack, index: u8) -> Result<()> {
    let value = locals.get_int(usize::from(index))?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn iload_w(locals: &LocalVariables, stack: &mut OperandStack, index: u16) -> Result<()> {
    let value = locals.get_int(usize::from(index))?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
#[inline]
pub(crate) fn iload_0(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_int(0)?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
#[inline]
pub(crate) fn iload_1(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_int(1)?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
#[inline]
pub(crate) fn iload_2(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_int(2)?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
#[inline]
pub(crate) fn iload_3(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = locals.get_int(3)?;
    stack.push_int(value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore)
#[inline]
pub(crate) fn istore(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u8,
) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn istore_w(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u16,
) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(usize::from(index), value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
#[inline]
pub(crate) fn istore_0(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(0, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
#[inline]
pub(crate) fn istore_1(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(1, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
#[inline]
pub(crate) fn istore_2(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(2, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
#[inline]
pub(crate) fn istore_3(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    locals.set_int(3, value)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iaload)
#[inline]
pub(crate) fn iaload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index) {
        FastArrayAccess::Ok(value) => {
            stack.push_int(value)?;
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
                expected: "int array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.iastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iastore)
#[inline]
pub(crate) fn iastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::write_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index, value) {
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
                expected: "int array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.iadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iadd)
#[inline]
pub(crate) fn iadd(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(i32::wrapping_add(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.isub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.isub)
#[inline]
pub(crate) fn isub(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(i32::wrapping_sub(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.imul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.imul)
#[inline]
pub(crate) fn imul(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(i32::wrapping_mul(value1, value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.idiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.idiv)
#[inline]
pub(crate) fn idiv(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;

    if value2 == 0 {
        return Err(ArithmeticException("/ by zero".to_string()).into());
    }

    stack.push_int(value1.wrapping_div(value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.irem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.irem)
#[inline]
pub(crate) fn irem(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;

    if value2 == 0 {
        return Err(ArithmeticException("/ by zero".to_string()).into());
    }

    stack.push_int(value1.wrapping_rem(value2))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ineg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ineg)
#[inline]
pub(crate) fn ineg(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    stack.push_int(value.wrapping_neg())?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ishl](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ishl)
#[inline]
pub(crate) fn ishl(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(value1 << (value2 & 0x1f))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ishr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ishr)
#[inline]
pub(crate) fn ishr(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(value1 >> (value2 & 0x1f))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iushr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iushr)
#[inline]
pub(crate) fn iushr(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    let result = if value1 > 0 {
        value1 >> (value2 & 0x1f)
    } else {
        #[expect(clippy::cast_sign_loss)]
        let value1 = value1 as u32;
        let result = value1 >> (value2 & 0x1f);
        zerocopy::transmute!(result)
    };
    stack.push_int(result)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iand](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iand)
#[inline]
pub(crate) fn iand(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(value1 & value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ior](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ior)
#[inline]
pub(crate) fn ior(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(value1 | value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ixor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ixor)
#[inline]
pub(crate) fn ixor(stack: &mut OperandStack) -> Result<()> {
    let value2 = stack.pop_int()?;
    let value1 = stack.pop_int()?;
    stack.push_int(value1 ^ value2)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iinc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iinc)
#[inline]
pub(crate) fn iinc(locals: &mut LocalVariables, index: u8, constant: i8) -> Result<()> {
    let index = usize::from(index);
    locals.increment_int(index, i32::from(constant))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.iinc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iinc)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn iinc_w(locals: &mut LocalVariables, index: u16, constant: i16) -> Result<()> {
    let index = usize::from(index);
    locals.increment_int(index, i32::from(constant))?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ireturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ireturn)
#[inline]
pub(crate) fn ireturn(
    stack: &mut OperandStack,
    return_type: Option<&FieldType>,
) -> Result<ExecutionResult> {
    let value = stack.pop_int()?;
    let value = match return_type {
        Some(FieldType::Base(BaseType::Boolean)) => value & 1,
        _ => value,
    };
    Ok(Return(Some(Value::Int(value))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::{InvalidOperand, JavaError};
    use crate::JavaError::ArithmeticException;
    use ristretto_classloader::Reference;

    #[test]
    fn test_iconst_m1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_m1(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_0() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_0(stack)?;
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_1(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_2() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_2(stack)?;
        assert_eq!(2, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_3() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_3(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_4() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_4(stack)?;
        assert_eq!(4, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iconst_5() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        iconst_5(stack)?;
        assert_eq!(5, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_int(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload(&locals, stack, 0)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload_w() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_int(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload_w(&locals, stack, 0)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload_0() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_int(0, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload_0(&locals, stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload_1() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(2);
        locals.set_int(1, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload_1(&locals, stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload_2() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(3);
        locals.set_int(2, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload_2(&locals, stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iload_3() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(4);
        locals.set_int(3, 42)?;
        let stack = &mut OperandStack::with_max_size(1);
        iload_3(&locals, stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_istore() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore(locals, stack, 0)?;
        assert_eq!(42, locals.get_int(0)?);
        Ok(())
    }

    #[test]
    fn test_istore_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore_w(locals, stack, 0)?;
        assert_eq!(42, locals.get_int(0)?);
        Ok(())
    }

    #[test]
    fn test_istore_0() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore_0(locals, stack)?;
        assert_eq!(42, locals.get_int(0)?);
        Ok(())
    }

    #[test]
    fn test_istore_1() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(2);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore_1(locals, stack)?;
        assert_eq!(42, locals.get_int(1)?);
        Ok(())
    }

    #[test]
    fn test_istore_2() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(3);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore_2(locals, stack)?;
        assert_eq!(42, locals.get_int(2)?);
        Ok(())
    }

    #[test]
    fn test_istore_3() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(4);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        istore_3(locals, stack)?;
        assert_eq!(42, locals.get_int(3)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_iaload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        iaload(stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_iaload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = iaload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "int array" && actual == "byte[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_iaload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = iaload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_iaload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = iaload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_iaload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = iaload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_iastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        iastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_iastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i8]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = iastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "int array" && actual == "byte[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_iastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_int(42)?;
        let result = iastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_iastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i32]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = iastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_iastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        let result = iastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[test]
    fn test_iadd() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(2)?;
        iadd(stack)?;
        assert_eq!(3, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iadd_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(i32::MAX)?;
        stack.push_int(1)?;
        iadd(stack)?;
        assert_eq!(i32::MIN, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_isub() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(2)?;
        stack.push_int(1)?;
        isub(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_isub_overflow() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(i32::MIN)?;
        stack.push_int(1)?;
        isub(stack)?;
        assert_eq!(i32::MAX, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_imul() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(2)?;
        stack.push_int(3)?;
        imul(stack)?;
        assert_eq!(6, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_idiv() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(6)?;
        stack.push_int(3)?;
        idiv(stack)?;
        assert_eq!(2, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_idiv_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(0)?;
        let result = idiv(stack);
        assert!(matches!(result, Err(JavaError(ArithmeticException(_)))));
        Ok(())
    }

    #[test]
    fn test_irem() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(2)?;
        irem(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_irem_divide_by_zero() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(0)?;
        let result = irem(stack);
        assert!(matches!(result, Err(JavaError(ArithmeticException(_)))));
        Ok(())
    }

    #[test]
    fn test_ineg() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(1)?;
        ineg(stack)?;
        assert_eq!(-1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_ineg_minimum() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(i32::MIN)?;
        ineg(stack)?;
        assert_eq!(i32::MIN, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_ishl() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(4)?;
        stack.push_int(1)?;
        ishl(stack)?;
        assert_eq!(8, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_ishr() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(4)?;
        stack.push_int(1)?;
        ishr(stack)?;
        assert_eq!(2, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iushr() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(4)?;
        stack.push_int(1)?;
        iushr(stack)?;
        assert_eq!(2, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iushr_negative_value1() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(-1)?;
        stack.push_int(28)?;
        iushr(stack)?;
        assert_eq!(15, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iand() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(2)?;
        stack.push_int(3)?;
        iand(stack)?;
        assert_eq!(2, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_ior() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(2)?;
        stack.push_int(4)?;
        ior(stack)?;
        assert_eq!(6, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_ixor() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_int(2)?;
        stack.push_int(3)?;
        ixor(stack)?;
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[test]
    fn test_iinc() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        locals.set_int(0, 1)?;
        iinc(locals, 0, 2)?;
        assert_eq!(3, locals.get_int(0)?);
        Ok(())
    }

    #[test]
    fn test_iinc_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        locals.set_int(0, 1)?;
        iinc_w(locals, 0, 2)?;
        assert_eq!(3, locals.get_int(0)?);
        Ok(())
    }

    #[test]
    fn test_iinc_wraps_and_preserves_invalid_slots() -> Result<()> {
        let mut locals = LocalVariables::new(vec![Value::Int(i32::MAX), Value::Long(7)]);
        iinc(&mut locals, 0, 1)?;
        assert_eq!(i32::MIN, locals.get_int(0)?);
        iinc_w(&mut locals, 0, -1)?;
        assert_eq!(i32::MAX, locals.get_int(0)?);
        assert!(iinc(&mut locals, 1, 1).is_err());
        assert_eq!(7, locals.get_long(1)?);
        assert!(iinc_w(&mut locals, 2, 1).is_err());
        Ok(())
    }

    #[test]
    fn test_ireturn() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        let result = ireturn(stack, None)?;
        assert!(matches!(result, Return(Some(Value::Int(42)))));
        stack.push_int(2)?;
        let result = ireturn(stack, Some(&FieldType::Base(BaseType::Boolean)))?;
        assert!(matches!(result, Return(Some(Value::Int(0)))));
        stack.push_int(3)?;
        let result = ireturn(stack, Some(&FieldType::Base(BaseType::Boolean)))?;
        assert!(matches!(result, Return(Some(Value::Int(1)))));
        Ok(())
    }

    #[test]
    fn test_ireturn_invalid_type() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = ireturn(stack, None);
        assert!(matches!(
            result,
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "int" && actual == "Object(null)"
        ));
        Ok(())
    }
}
