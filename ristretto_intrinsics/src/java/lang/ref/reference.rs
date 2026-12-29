use ristretto_classfile::VersionSpecification::{GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, GcObject, JavaReferenceField, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result};
use ristretto_types::{Thread, VM};
use std::sync::Arc;

#[intrinsic_method("java/lang/ref/Reference.clear0()V", GreaterThanOrEqual(JAVA_17))]
pub fn clear_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let mut object = object.as_object_mut()?;
    let slot = object
        .class()
        .java_reference_field_slot(JavaReferenceField::Referent)?;
    object.set_value_at_slot(slot, Value::Object(None))?;
    Ok(None)
}

/// Zero-refcount fast path for `java/lang/ref/Reference.get0()Ljava/lang/Object;`.
///
/// # Errors
/// Never returns an error; delegates malformed argument lists to `get_0`.
pub fn get_0_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(reference))] = args else {
        return Ok(None);
    };
    Ok(reference.try_read_referent_fast())
}

// JDK-8352565 was backported to 21.0.13 and 25.0.5; earlier updates lack get0().
#[intrinsic_method(
    "java/lang/ref/Reference.get0()Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = get_0_fast
)]
pub fn get_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let reference = parameters.pop()?;
    let reference = reference.as_object_ref()?;
    let slot = reference
        .class()
        .java_reference_field_slot(JavaReferenceField::Referent)?;
    Ok(Some(reference.value_at_slot(slot)?))
}

#[intrinsic_method(
    "java/lang/ref/Reference.getAndClearReferencePendingList()Ljava/lang/ref/Reference;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_and_clear_reference_pending_list<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let mut head = Value::Object(None);
    while let Some((header, root_slot)) = gc.take_pending_flat_reference() {
        let value = Value::Object(Some(GcObject::from_owned_root(gc, header, root_slot)));
        {
            let mut object = value.as_object_mut()?;
            let slot = object
                .class()
                .java_reference_field_slot(JavaReferenceField::Discovered)?;
            object.set_value_at_slot(slot, head)?;
        }
        head = value;
    }
    Ok(Some(head))
}

#[intrinsic_method(
    "java/lang/ref/Reference.hasReferencePendingList()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn has_reference_pending_list<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(
        thread.vm()?.garbage_collector().has_pending_references(),
    )))
}

/// Zero-refcount fast path for `java/lang/ref/Reference.refersTo0(Ljava/lang/Object;)Z`.
///
/// # Errors
/// Never returns an error; delegates malformed argument lists to `refers_to_0`.
pub fn refers_to_0_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(reference)),
        BorrowedValue::Object(target),
    ] = args
    else {
        return Ok(None);
    };
    Ok(reference
        .try_referent_refers_to_fast(*target)
        .map(|matched| BorrowedReturn::Int(i32::from(matched))))
}

#[intrinsic_method(
    "java/lang/ref/Reference.refersTo0(Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_17),
    fast_sync = refers_to_0_fast
)]
pub fn refers_to_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object_parameter = parameters.pop()?;
    let reference = parameters.pop()?;
    let reference = reference.as_object_ref()?;
    let refers_to = reference.referent_refers_to(&object_parameter)?;
    Ok(Some(Value::from(refers_to)))
}

#[intrinsic_method(
    "java/lang/ref/Reference.waitForReferencePendingList()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn wait_for_reference_pending_list<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let gc = thread.vm()?.garbage_collector().clone();
    gc.wait_for_pending_references().await;
    Ok(None)
}

/// Java 8 uses a different pending-reference loop from later JDKs.
#[intrinsic_method(
    "java/lang/ref/Reference.tryHandlePending(Z)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn try_handle_pending<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wait = parameters.pop_bool()?;
    let gc = thread.vm()?.garbage_collector().clone();
    if wait {
        gc.wait_for_pending_references().await;
    }
    let Some((header, root_slot)) = gc.take_pending_flat_reference() else {
        return Ok(Some(Value::from(false)));
    };
    let reference = Value::Object(Some(GcObject::from_owned_root(&gc, header, root_slot)));
    let cleaner = reference.as_object_ref()?.class().name() == "sun/misc/Cleaner";
    if cleaner {
        thread
            .invoke("sun/misc/Cleaner", "clean()V", &[reference])
            .await?;
    } else {
        let queue = {
            let object = reference.as_object_ref()?;
            let slot = object
                .class()
                .java_reference_field_slot(JavaReferenceField::Queue)?;
            object.value_at_slot(slot)?
        };
        thread
            .invoke(
                "java/lang/ref/ReferenceQueue",
                "enqueue(Ljava/lang/ref/Reference;)Z",
                &[queue, reference],
            )
            .await?;
    }
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_get_0_preserves_identity_and_observes_clear() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let value = "referent".to_object(&thread).await?;
        let reference = vm
            .object(
                "java/lang/ref/WeakReference",
                "Ljava/lang/Object;",
                std::slice::from_ref(&value),
            )
            .await?;
        let result = get_0(thread.clone(), Parameters::new(vec![reference.clone()]))?;
        assert!(matches!(
            (&result, &value),
            (Some(Value::Object(Some(actual))), Value::Object(Some(expected)))
                if actual.ptr_eq(expected)
        ));
        clear_0(thread.clone(), Parameters::new(vec![reference.clone()]))?;
        assert_eq!(
            get_0(thread, Parameters::new(vec![reference]))?,
            Some(Value::Object(None))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_clear_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let value = "foo".to_object(&thread).await?;
        let weak_reference = vm
            .object(
                "java/lang/ref/WeakReference",
                "Ljava/lang/Object;",
                &[value],
            )
            .await?;
        let mut parameters = Parameters::default();
        parameters.push(weak_reference.clone());

        let result = clear_0(thread, parameters)?;
        assert_eq!(result, None);
        let weak_reference = weak_reference.as_object_ref()?;
        let referent = weak_reference.value("referent")?;
        assert_eq!(referent, Value::Object(None));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_and_clear_reference_pending_list() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_clear_reference_pending_list(thread, Parameters::default())?
            .expect("pending list");
        assert_eq!(result, Value::Object(None));
        Ok(())
    }

    #[tokio::test]
    async fn test_has_reference_pending_list() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let value =
            has_reference_pending_list(thread, Parameters::default())?.expect("has pending list");
        let has_pending_list = value.as_bool()?;
        assert!(!has_pending_list);
        Ok(())
    }

    #[tokio::test]
    async fn test_refers_to_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let value = "foo".to_object(&thread).await?;
        let weak_reference = vm
            .object(
                "java/lang/ref/WeakReference",
                "Ljava/lang/Object;",
                std::slice::from_ref(&value),
            )
            .await?;
        let mut parameters = Parameters::default();
        parameters.push(weak_reference);
        parameters.push(value);
        let value = refers_to_0(thread, parameters)?.expect("refers to");
        let refers_to = value.as_bool()?;
        assert!(refers_to);
        Ok(())
    }

    #[tokio::test]
    async fn test_refers_to_0_uses_identity() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let class = thread.class("java/lang/Object").await?;
        let referent = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(class.clone())?,
        );
        let distinct = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(class)?,
        );
        assert_eq!(referent, distinct);
        let reference = vm
            .object(
                "java/lang/ref/WeakReference",
                "Ljava/lang/Object;",
                std::slice::from_ref(&referent),
            )
            .await?;
        for (candidate, expected) in [
            (distinct, false),
            (referent, true),
            (Value::Object(None), false),
        ] {
            let parameters = Parameters::new(vec![reference.clone(), candidate]);
            assert_eq!(
                refers_to_0(thread.clone(), parameters)?,
                Some(Value::from(expected))
            );
        }
        clear_0(thread.clone(), Parameters::new(vec![reference.clone()]))?;
        let parameters = Parameters::new(vec![reference, Value::Object(None)]);
        assert_eq!(refers_to_0(thread, parameters)?, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_for_reference_pending_list() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(10),
            wait_for_reference_pending_list(thread, Parameters::default()),
        )
        .await;
        assert!(
            result.is_err(),
            "pending-list wait must block when the list is empty"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_reference_fast_paths_and_java8_try_handle_pending() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let val = "ref".to_object(&thread).await?;
        let weak = vm
            .object(
                "java/lang/ref/WeakReference",
                "Ljava/lang/Object;",
                std::slice::from_ref(&val),
            )
            .await?;

        assert!(get_0_fast(&thread, &[])?.is_none());
        assert!(refers_to_0_fast(&thread, &[])?.is_none());
        if let (Value::Object(Some(ref_obj)), Value::Object(Some(target))) = (&weak, &val) {
            let ref_bo = ristretto_classloader::BorrowedObject::from_gc_object(ref_obj);
            let tgt_bo = ristretto_classloader::BorrowedObject::from_gc_object(target);
            let _ = get_0_fast(&thread, &[BorrowedValue::Object(Some(ref_bo))])?;
            let _ = refers_to_0_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(ref_bo)),
                    BorrowedValue::Object(Some(tgt_bo)),
                ],
            )?;
        }

        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let res = try_handle_pending(thread8, Parameters::new(vec![Value::from(false)])).await?;
        assert_eq!(res, Some(Value::from(false)));
        Ok(())
    }
}
