use crate::Error::InvalidStackValue;
use crate::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use crate::Result;
use crate::flat_fast;
use crate::operand_stack::OperandStack;
use ristretto_classloader::{FastArrayAccess, GcObject};
use ristretto_gc::TYPE_ID_SHORT_ARRAY;

/// # References
///
/// - [JVMS §6.5.saload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.saload)
#[inline]
pub(crate) fn saload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    match flat_fast::read_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index) {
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
                expected: "short array".to_string(),
                actual,
            })
        }
    }
}

/// # References
///
/// - [JVMS §6.5.sastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.sastore)
#[inline]
pub(crate) fn sastore(stack: &mut OperandStack) -> Result<()> {
    let value = stack.pop_int()?;
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    #[expect(clippy::cast_possible_truncation)]
    let short = value as i16;
    match flat_fast::write_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index, short) {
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
                expected: "short array".to_string(),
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
    async fn test_saload() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        saload(stack)?;
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_saload_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = saload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "short array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_saload_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = saload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_saload_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = saload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_saload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = saload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_sastore() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        sastore(stack)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_sastore_invalid_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = sastore(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "short array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_sastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push_int(42)?;
        let result = sastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_sastore_invalid_index() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![3i16]);
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push_int(42)?;
        let result = sastore(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_sastore_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push_int(42)?;
        let result = sastore(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }
}
