use crate::Error::InternalError;
use crate::JavaError::{
    AbstractMethodError, IllegalAccessError, IncompatibleClassChangeError, NullPointerException,
};
use crate::Result;
use crate::frame::{ExecutionResult, Frame, MethodCall};
use crate::instruction::{receiver_class, resolve_method_ref};
use crate::intrinsic_methods::IntrinsicMethod;
use crate::method_ref_cache::{
    InvokeKind, ReceiverTarget, ResolvedMethodRef, method_can_inline_interpret,
};
use crate::operand_stack::OperandStack;
use ristretto_classloader::{ResolvedMethod, Value};
use ristretto_types::Assignable;
use std::sync::Arc;

/// Invokeinterface instruction implementation.
///
/// # References
///
/// - [JVMS §6.5.invokeinterface](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.5.invokeinterface)
#[inline]
pub(crate) async fn invokeinterface(
    frame: &Frame,
    stack: &mut OperandStack,
    method_index: u16,
    _count: u8,
) -> Result<ExecutionResult> {
    // Resolve the interface method with JPMS checks and caching
    let resolution = resolve_method_ref(frame, method_index, InvokeKind::Interface).await?;

    let parameters = stack.drain_last(resolution.param_count + 1);
    let receiver = parameters
        .first()
        .ok_or_else(|| InternalError("Expected object reference".to_string()))?;
    let (target, intrinsic) = select_interface_target(frame, &resolution, receiver).await?;
    Ok(ExecutionResult::Call(MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Resolved(intrinsic),
        class: target.declaring_class,
        method: target.method,
        parameters: parameters.into(),
        has_return_type: resolution.has_return_type,
    }))
}

/// Shared interface selection after symbolic resolution. The receiver is owned
/// while array-class loading or interface membership checks can suspend.
pub(crate) async fn select_interface_target(
    frame: &Frame,
    resolution: &ResolvedMethodRef,
    receiver: &Value,
) -> Result<(ResolvedMethod, Option<IntrinsicMethod>)> {
    let thread = frame.thread()?;
    select_interface_target_for_thread(&thread, resolution, receiver).await
}

pub(crate) async fn select_interface_target_for_thread(
    thread: &Arc<crate::Thread>,
    resolution: &ResolvedMethodRef,
    receiver: &Value,
) -> Result<(ResolvedMethod, Option<IntrinsicMethod>)> {
    let object_class = if let Some(class) = receiver_class(receiver)? {
        class
    } else {
        let Value::Object(Some(reference)) = receiver else {
            return Err(NullPointerException(None).into());
        };
        let class_name = reference.class_name()?;
        thread.class(&class_name).await?
    };
    if let Some(target) = resolution.dispatch.get(&object_class) {
        return Ok((
            ResolvedMethod {
                declaring_class: target.class.clone(),
                method: target.method.clone(),
            },
            target.intrinsic,
        ));
    }

    // Check object implements interface
    if !resolution
        .referenced_class
        .is_assignable_from(thread.as_ref(), &object_class)
        .await?
    {
        return Err(IncompatibleClassChangeError(
            [
                object_class.name(),
                " does not implement ",
                resolution.referenced_class.name(),
            ]
            .concat(),
        )
        .into());
    }

    // A resolved private method is invoked directly; it cannot be overridden.
    let resolved = ResolvedMethod {
        declaring_class: resolution.declaring_class.clone(),
        method: resolution.method.clone(),
    };
    let ResolvedMethod {
        declaring_class: resolved_class,
        method: resolved_method,
    } = object_class.select_method(&resolved)?;

    let class_name = resolved_class.name();
    let method_name = resolution.method_name.as_str();
    if resolved_method.is_static() {
        return Err(IncompatibleClassChangeError(
            ["Method ", class_name, ".", method_name, " is static"].concat(),
        )
        .into());
    }

    // Check selected method accessibility before abstractness, as required by JVMS 6.5.
    // JVMS 6.5 permits private interface methods, including nestmate calls.
    // Member access was checked during resolution.
    if !resolved_method.is_public() && !resolved_method.is_private() {
        return Err(IllegalAccessError(
            ["Method ", class_name, ".", method_name, " is not public"].concat(),
        )
        .into());
    }

    if resolved_method.is_abstract() {
        return Err(AbstractMethodError(
            ["Method ", class_name, ".", method_name, " is abstract"].concat(),
        )
        .into());
    }

    let vm = thread.vm()?;
    let intrinsic = vm
        .method_registry()
        .method(
            resolved_class.name(),
            resolved_method.name(),
            resolved_method.descriptor(),
        )
        .copied();
    let receiver_type_id = object_class.gc_type_id(vm.garbage_collector()).unwrap_or(0);
    let can_inline_interpret = method_can_inline_interpret(&resolved_method, intrinsic);
    resolution.dispatch.store(ReceiverTarget {
        receiver_type_id,
        intrinsic,
        receiver_class: object_class,
        class: resolved_class.clone(),
        method: resolved_method.clone(),
        can_inline_interpret,
    });

    Ok((
        ResolvedMethod {
            declaring_class: resolved_class,
            method: resolved_method,
        },
        intrinsic,
    ))
}
