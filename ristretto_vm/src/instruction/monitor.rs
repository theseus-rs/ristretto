use crate::Result;
use crate::frame::ExecutionResult;
use crate::frame::ExecutionResult::Continue;
use crate::frame::Frame;
use crate::operand_stack::OperandStack;

/// # References
///
/// - [JVMS §6.5.monitorenter](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorenter)
#[inline]
pub(crate) async fn monitorenter(
    frame: &Frame,
    stack: &mut OperandStack,
) -> Result<ExecutionResult> {
    let object = stack.pop_object()?;
    let Some(reference) = object else {
        return Err(crate::JavaError::NullPointerException(None).into());
    };

    if let Err(error) = frame.thread()?.enter_monitor(&reference).await {
        if matches!(error, crate::Error::ContinuationPreempt { .. }) {
            // Restore the monitor object onto the operand stack so re-executing `monitorenter`
            // after continuation thaw observes the original stack state.
            stack.push_object(Some(reference))?;
        }
        return Err(error);
    }

    Ok(Continue)
}

/// # References
///
/// - [JVMS §6.5.monitorexit](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorexit)
#[inline]
pub(crate) async fn monitorexit(
    frame: &Frame,
    stack: &mut OperandStack,
) -> Result<ExecutionResult> {
    let object = stack.pop_object()?;
    let Some(reference) = object else {
        return Err(crate::JavaError::NullPointerException(None).into());
    };

    frame.thread()?.exit_monitor(&reference)?;

    Ok(Continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Value;

    #[tokio::test]
    async fn test_monitorenter_and_monitorexit_null_and_valid() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let mut stack = OperandStack::with_max_size(4);

        // Null monitorenter and monitorexit -> NullPointerException
        stack.push(Value::Object(None))?;
        assert!(monitorenter(&frame, &mut stack).await.is_err());
        stack.push(Value::Object(None))?;
        assert!(monitorexit(&frame, &mut stack).await.is_err());

        // Valid enter and exit
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        stack.push(obj.clone())?;
        assert!(matches!(monitorenter(&frame, &mut stack).await?, Continue));
        stack.push(obj)?;
        assert!(matches!(monitorexit(&frame, &mut stack).await?, Continue));
        Ok(())
    }
}
