use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::Result;
use crate::frame::{ExecutionResult, Frame, MethodCall};
use crate::instruction::resolve_method_ref;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use crate::operand_stack::OperandStack;

/// Invokespecial instruction implementation.
///
/// # References
///
/// - [JVMS §6.5.invokespecial](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokespecial)
#[inline]
pub(crate) async fn invokespecial(
    frame: &Frame,
    stack: &mut OperandStack,
    method_index: u16,
) -> Result<ExecutionResult> {
    // Resolve the method with JPMS checks and caching
    let resolution = resolve_method_ref(frame, method_index, InvokeKind::Special).await?;

    match stack.peek_frame_at(resolution.param_count)? {
        FrameValue::Object(href) if !href.is_null() => {}
        FrameValue::Object(_) => return Err(NullPointerException(None).into()),
        _ => return Err(InternalError("Expected object reference".to_string())),
    }
    let (target, intrinsic) =
        resolution.select_special(frame.class(), frame.thread()?.vm()?.method_registry())?;

    // +1 for the receiver (this)
    let parameters = stack.drain_last(resolution.param_count + 1);
    Ok(ExecutionResult::Call(MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Resolved(intrinsic),
        class: target.declaring_class,
        method: target.method,
        parameters: parameters.into(),
        has_return_type: resolution.has_return_type,
    }))
}
