//! Synchronous invocation fast path shared by the four symbolic invoke instructions.

use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::Result;
use crate::flat_fast;
use crate::frame::{CallParameters, ExecutionResult, Frame, MethodCall};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, ReceiverCache, ReceiverTarget};
use crate::operand_stack::OperandStack;
use ristretto_classloader::{Class, Value};
use ristretto_gc::GarbageCollector;
use std::sync::Arc;

/// Ordinary objects and reference arrays carry their actual class, including loader identity.
/// Primitive arrays need the class-loading slow path.
pub(crate) fn receiver_class(value: &Value) -> Result<Option<Arc<Class>>> {
    match value {
        Value::Object(Some(reference)) => Ok(reference.object_class().ok()),
        Value::Object(None) => Err(NullPointerException(None).into()),
        _ => Err(InternalError("Expected object reference".to_string())),
    }
}

/// Borrow the receiver's target directly from its flat `HeapRef` via `type_id` (zero refcounts).
#[inline]
pub(crate) fn receiver_target_from_href<'a>(
    gc: Option<&GarbageCollector>,
    href: ristretto_gc::HeapRef,
    cache: &'a ReceiverCache,
) -> Result<Option<&'a ReceiverTarget>> {
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    let tid = flat_fast::header_type_id(href);
    if let Some(target) = cache.get_by_type_id(tid) {
        return Ok(Some(target));
    }
    let Some(gc) = gc else {
        return Ok(None);
    };
    let Some(class) = flat_fast::header_class_ref(gc, href) else {
        return Ok(None);
    };
    Ok(cache.get_by_ref(class))
}

/// Borrow the receiver's class directly from its flat `HeapRef` with zero atomic refcounts.
#[inline]
fn receiver_target<'a>(
    gc: Option<&GarbageCollector>,
    value: FrameValue,
    cache: &'a ReceiverCache,
) -> Result<Option<&'a ReceiverTarget>> {
    match value {
        FrameValue::Object(href) => receiver_target_from_href(gc, href, cache),
        _ => Err(InternalError("Expected object reference".to_string())),
    }
}

/// A miss leaves every operand in place for the explicit slow instruction.
#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
pub(crate) fn try_invoke(
    frame: &Frame,
    stack: &OperandStack,
    index: u16,
    kind: InvokeKind,
) -> Result<Option<ExecutionResult>> {
    let method_refs = frame.method_refs()?;
    if method_refs.is_invalidated() {
        return Ok(None);
    }
    let Some(resolution) = method_refs.get(index).and_then(|entry| entry.get(kind)) else {
        return Ok(None);
    };
    if resolution.has_call_site_type() {
        return Ok(None);
    }
    let receiver_count = usize::from(kind != InvokeKind::Static);
    let (class, method, intrinsic) = if kind == InvokeKind::Static {
        if !resolution.declaring_class.is_initialized()? {
            return Ok(None);
        }
        (
            resolution.declaring_class.clone(),
            resolution.method.clone(),
            resolution.intrinsic,
        )
    } else {
        let receiver = stack.peek_frame_at(resolution.param_count)?;
        if kind == InvokeKind::Special
            || (kind == InvokeKind::Virtual && resolution.method.is_private())
        {
            // These calls still require a non-null reference, but no receiver-class lookup.
            match receiver {
                FrameValue::Object(href) if !href.is_null() => {}
                FrameValue::Object(_) => return Err(NullPointerException(None).into()),
                _ => return Err(InternalError("Expected object reference".to_string())),
            }
            if kind == InvokeKind::Special {
                if let Some(target) = resolution.special_target_fast() {
                    (
                        target.class.clone(),
                        target.method.clone(),
                        target.intrinsic,
                    )
                } else {
                    let (target, intrinsic) = resolution
                        .select_special(frame.class(), frame.thread()?.vm()?.method_registry())?;
                    (target.declaring_class, target.method, intrinsic)
                }
            } else {
                (
                    resolution.declaring_class.clone(),
                    resolution.method.clone(),
                    resolution.intrinsic,
                )
            }
        } else {
            let gc = stack.collector().map(Arc::as_ref);
            let Some(target) = receiver_target(gc, receiver, &resolution.dispatch)? else {
                return Ok(None);
            };
            (
                target.class.clone(),
                target.method.clone(),
                target.intrinsic,
            )
        }
    };
    Ok(Some(ExecutionResult::Call(MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Resolved(intrinsic),
        class,
        method,
        parameters: CallParameters::Stack(resolution.param_count + receiver_count),
        has_return_type: resolution.has_return_type,
    })))
}
