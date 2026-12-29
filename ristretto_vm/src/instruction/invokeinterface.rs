use crate::Error::InternalError;
use crate::JavaError::{
    AbstractMethodError, IllegalAccessError, IncompatibleClassChangeError, NullPointerException,
};
use crate::Result;
use crate::frame::{ExecutionResult, Frame, MethodCall};
use crate::instruction::{receiver_class, resolve_method_ref};
use crate::intrinsic_methods::BoundIntrinsic;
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
) -> Result<(ResolvedMethod, Option<BoundIntrinsic>)> {
    let thread = frame.thread()?;
    select_interface_target_for_thread(&thread, resolution, receiver).await
}

pub(crate) async fn select_interface_target_for_thread(
    thread: &Arc<crate::Thread>,
    resolution: &ResolvedMethodRef,
    receiver: &Value,
) -> Result<(ResolvedMethod, Option<BoundIntrinsic>)> {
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
    let method_name = resolution.method.name();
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
        .bind(resolved_class.name(), &resolved_method)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::GcObject;

    #[tokio::test]
    async fn test_select_interface_target_errors_and_cache() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let cs_cls = thread.class("java/lang/CharSequence").await?;
        let len_m = cs_cls.try_get_method("length", "()I")?;
        let res = ResolvedMethodRef::new(
            cs_cls.clone(),
            cs_cls.clone(),
            len_m,
            InvokeKind::Interface,
            "()I",
            None,
        );

        // Null receiver -> NPE
        assert!(
            select_interface_target_for_thread(&thread, &res, &Value::Object(None))
                .await
                .is_err()
        );

        // Non-implementing receiver -> IncompatibleClassChangeError
        let obj_cls = thread.class("java/lang/Object").await?;
        let obj_val = Value::Object(Some(GcObject::try_new_instance(gc, &obj_cls)?));
        assert!(
            select_interface_target_for_thread(&thread, &res, &obj_val)
                .await
                .is_err()
        );

        // Implementing receiver (String) -> resolves & caches; 2nd call hits cache
        let str_cls = thread.class("java/lang/String").await?;
        let str_val = Value::Object(Some(GcObject::try_new_instance(gc, &str_cls)?));
        let (t1, _) = select_interface_target_for_thread(&thread, &res, &str_val).await?;
        let (t2, _) = select_interface_target_for_thread(&thread, &res, &str_val).await?;
        assert!(Arc::ptr_eq(&t1.method, &t2.method));
        Ok(())
    }
}
