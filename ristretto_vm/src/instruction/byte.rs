use crate::Error::InvalidStackValue;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::Result;
use crate::flat_fast;
use crate::operand_stack::OperandStack;
use ristretto_classloader::{FastArrayAccess, GcObject};

/// # References
///
/// - [JVMS §6.5.baload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.baload)
#[inline]
pub(crate) fn baload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_byte_elem(href, index) {
        FastArrayAccess::Ok(value) => {
            stack.push_int(i32::from(value))?;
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
                expected: "byte or boolean array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.bastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.bastore)
#[inline]
pub(crate) fn bastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::write_byte_elem(href, index, value) {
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
                expected: "byte or boolean array".to_string(),
                actual,
            })
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::Error::JavaError;
    use ristretto_classloader::{Reference, Value};

    #[tokio::test]
    async fn bastore_boolean_uses_low_bit() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let array = Value::new_object(vm.garbage_collector(), Reference::BooleanArray(vec![0]));
        for value in [2, 3, -1, -2, 128, 255, i32::MIN, i32::MAX] {
            let mut stack = OperandStack::with_max_size(3);
            stack.push(array.clone())?;
            stack.push_int(0)?;
            stack.push_int(value)?;
            bastore(&mut stack)?;
            stack.push(array.clone())?;
            stack.push_int(0)?;
            baload(&mut stack)?;
            assert_eq!(stack.pop_int()?, value & 1);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_baload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        baload(stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_baload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = baload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "byte or boolean array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_baload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = baload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException{ index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_baload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = baload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException{ index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_baload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = baload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_bastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        bastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_bastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = bastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "byte or boolean array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_bastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_int(42)?;
        let result = bastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException{ index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_bastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i8]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = bastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException{ index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_bastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        let result = bastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }
}
