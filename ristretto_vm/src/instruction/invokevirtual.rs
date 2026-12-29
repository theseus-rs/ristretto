use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::Result;
use crate::frame::{ExecutionResult, Frame, MethodCall};
use crate::instruction::{receiver_class, resolve_method_ref};
use crate::intrinsic_methods::BoundIntrinsic;
use crate::method_ref_cache::{
    InvokeKind, ReceiverTarget, ResolvedMethodRef, method_can_inline_interpret,
};
use crate::operand_stack::OperandStack;
use ristretto_classloader::{ResolvedMethod, Value};
use ristretto_types::JavaError;
use std::sync::Arc;

/// Invokevirtual instruction implementation.
///
/// # References
///
/// - [JVMS §6.5.invokevirtual](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokevirtual)
#[inline]
pub(crate) async fn invokevirtual(
    frame: &Frame,
    stack: &mut OperandStack,
    method_index: u16,
) -> Result<ExecutionResult> {
    // Resolve the method with JPMS checks and caching
    let resolution = resolve_method_ref(frame, method_index, InvokeKind::Virtual).await?;

    // +1 for the receiver (this)
    let parameters = stack.drain_last(resolution.param_count + 1);
    let receiver = parameters
        .first()
        .ok_or_else(|| InternalError("Expected object reference".to_string()))?;
    let (target, intrinsic) = select_virtual_target(frame, &resolution, receiver).await?;
    Ok(ExecutionResult::Call(MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Resolved(intrinsic),
        class: target.declaring_class,
        method: target.method,
        parameters: match resolution.call_site_info() {
            Some(site) => crate::frame::CallParameters::Polymorphic(parameters, site),
            None => parameters.into(),
        },
        has_return_type: resolution.has_return_type,
    }))
}

/// Shared by interpreted and generated calls. Resolve the symbolic method before
/// entering; receiver null/selection checks occur here, with no payload guard
/// held across class loading. The cache retains only successful receiver targets.
pub(crate) async fn select_virtual_target(
    frame: &Frame,
    resolution: &ResolvedMethodRef,
    receiver: &Value,
) -> Result<(ResolvedMethod, Option<BoundIntrinsic>)> {
    let thread = frame.thread()?;
    select_virtual_target_for_thread(&thread, resolution, receiver).await
}

pub(crate) async fn select_virtual_target_for_thread(
    thread: &Arc<crate::Thread>,
    resolution: &ResolvedMethodRef,
    receiver: &Value,
) -> Result<(ResolvedMethod, Option<BoundIntrinsic>)> {
    let reference = match receiver {
        Value::Object(Some(reference)) => reference,
        Value::Object(None) => {
            return Err(NullPointerException(None).into());
        }
        _ => {
            return Err(InternalError("Expected object reference".to_string()));
        }
    };

    if resolution.has_call_site_type() {
        return Ok((
            ResolvedMethod {
                declaring_class: resolution.declaring_class.clone(),
                method: resolution.method.clone(),
            },
            resolution.intrinsic,
        ));
    }

    // Virtual dispatch: if method is not private, look up in receiver's actual class
    let resolved = ResolvedMethod {
        declaring_class: resolution.declaring_class.clone(),
        method: resolution.method.clone(),
    };
    let (class, method, intrinsic) = if resolution.method.is_private() {
        (
            resolution.declaring_class.clone(),
            resolution.method.clone(),
            resolution.intrinsic,
        )
    } else {
        let object_class = if let Some(class) = receiver_class(receiver)? {
            class
        } else {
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
        let target = match object_class.select_method(&resolved) {
            Ok(result) => result,
            Err(_) if object_class.is_interface() => {
                // Per JVMS §5.4.6, interfaces implicitly extend java.lang.Object.
                // If the method isn't found on the interface hierarchy, check Object.
                let object_class = thread.class("java/lang/Object").await?;
                object_class.select_method(&resolved)?
            }
            Err(e) => {
                return Err(e.into());
            }
        };
        let class_name = target.declaring_class.name();
        let method_name = resolution.method.name();
        if target.method.is_static() {
            return Err(JavaError::IncompatibleClassChangeError(
                ["Method ", class_name, ".", method_name, " is static"].concat(),
            )
            .into());
        }
        if target.method.is_abstract() {
            return Err(JavaError::AbstractMethodError(
                ["Method ", class_name, ".", method_name, " is abstract"].concat(),
            )
            .into());
        }
        let vm = thread.vm()?;
        let intrinsic = vm
            .method_registry()
            .bind(target.declaring_class.name(), &target.method)?;
        let receiver_type_id = object_class.gc_type_id(vm.garbage_collector()).unwrap_or(0);
        let can_inline_interpret = method_can_inline_interpret(&target.method, intrinsic);
        resolution.dispatch.store(ReceiverTarget {
            receiver_type_id,
            intrinsic,
            receiver_class: object_class,
            class: target.declaring_class.clone(),
            method: target.method.clone(),
            can_inline_interpret,
        });
        (target.declaring_class, target.method, intrinsic)
    };

    Ok((
        ResolvedMethod {
            declaring_class: class,
            method,
        },
        intrinsic,
    ))
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::VM;
    use ristretto_classloader::MethodResolutionError;

    #[tokio::test]
    async fn test_lookup_method_in_hierarchy() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.util.TreeMap").await?;
        let resolved = class.resolve_method("size", "()I")?;
        assert_eq!(resolved.declaring_class.name(), "java/util/TreeMap");
        assert_eq!(resolved.method.name(), "size");
        assert_eq!(resolved.method.descriptor(), "()I");
        Ok(())
    }

    #[tokio::test]
    async fn test_lookup_method_in_hierarchy_super_class() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.util.ArrayList").await?;
        let resolved = class.resolve_method("toString", "()Ljava/lang/String;")?;
        assert_eq!(
            resolved.declaring_class.name(),
            "java/util/AbstractCollection"
        );
        assert_eq!(resolved.method.name(), "toString");
        assert_eq!(resolved.method.descriptor(), "()Ljava/lang/String;");
        Ok(())
    }

    #[tokio::test]
    async fn test_lookup_method_in_hierarchy_not_found() -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class("java.util.TreeMap").await?;
        let result = class.resolve_method("foo", "()V");
        assert!(matches!(
            result,
            Err(MethodResolutionError::NoSuchMethod(message))
            if message == "Method foo()V not found in class java/util/TreeMap"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_select_virtual_target_short_circuits_varhandle_signature() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        if vm.java_major_version() < 9 {
            return Ok(());
        }
        let vh_class = thread.class("java/lang/invoke/VarHandle").await?;
        let get_method =
            vh_class.try_get_method("get", "([Ljava/lang/Object;)Ljava/lang/Object;")?;
        let obj_class = thread.class("java/lang/Object").await?;
        let int_class = thread.class("int").await?;
        let mut resolution = ResolvedMethodRef::new(
            vh_class.clone(),
            vh_class.clone(),
            get_method.clone(),
            InvokeKind::Virtual,
            "(Ljava/lang/Object;)I",
            None,
        );
        resolution.call_site_signature = Some(Arc::new(ristretto_types::CallSiteSignature {
            return_type: int_class,
            parameter_types: Box::new([obj_class.clone()]),
        }));
        assert!(resolution.has_call_site_type());
        // Pass an unrelated receiver (Object) to verify virtual selection is bypassed when
        // `call_site_signature` is set (would fail with NoSuchMethodError if dispatched dynamically).
        let receiver = Value::Object(Some(ristretto_classloader::GcObject::try_new_instance(
            vm.garbage_collector(),
            &obj_class,
        )?));
        let (target, _) = select_virtual_target_for_thread(&thread, &resolution, &receiver).await?;
        assert!(Arc::ptr_eq(&target.declaring_class, &vh_class));
        assert!(Arc::ptr_eq(&target.method, &get_method));
        Ok(())
    }

    #[tokio::test]
    async fn test_select_virtual_target_error_paths() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj_cls = thread.class("java/lang/Object").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let to_str = obj_cls.try_get_method("toString", "()Ljava/lang/String;")?;
        let res = ResolvedMethodRef::new(
            obj_cls.clone(),
            obj_cls.clone(),
            to_str,
            InvokeKind::Virtual,
            "()Ljava/lang/String;",
            None,
        );
        // Null receiver -> NPE; non-object receiver -> InternalError
        assert!(
            select_virtual_target_for_thread(&thread, &res, &Value::Object(None))
                .await
                .is_err()
        );
        assert!(
            select_virtual_target_for_thread(&thread, &res, &Value::Int(5))
                .await
                .is_err()
        );

        // Static method selected -> IncompatibleClassChangeError
        let val_of = str_cls.try_get_method("valueOf", "(I)Ljava/lang/String;")?;
        let static_res = ResolvedMethodRef::new(
            str_cls.clone(),
            str_cls.clone(),
            val_of,
            InvokeKind::Virtual,
            "(I)Ljava/lang/String;",
            None,
        );
        let str_val = Value::Object(Some(ristretto_classloader::GcObject::try_new_instance(
            gc, &str_cls,
        )?));
        assert!(
            select_virtual_target_for_thread(&thread, &static_res, &str_val)
                .await
                .is_err()
        );

        // Abstract method selected -> AbstractMethodError
        let num_cls = thread.class("java/lang/Number").await?;
        let int_val = num_cls.try_get_method("intValue", "()I")?;
        let abs_res = ResolvedMethodRef::new(
            num_cls.clone(),
            num_cls.clone(),
            int_val,
            InvokeKind::Virtual,
            "()I",
            None,
        );
        let num_val = Value::Object(Some(ristretto_classloader::GcObject::try_new_instance(
            gc, &num_cls,
        )?));
        assert!(
            select_virtual_target_for_thread(&thread, &abs_res, &num_val)
                .await
                .is_err()
        );
        Ok(())
    }
}
