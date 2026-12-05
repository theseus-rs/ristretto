//! A held object-array slice preserves roots while collection finishes independently.
#![expect(clippy::panic_in_result_fn)]
use ristretto_classfile::{ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType};
use ristretto_classloader::{
    Class, GcObject, GcObjectWeak, Object, ObjectArray, Reference, Result, Value,
};
use ristretto_gc::{Configuration, GarbageCollector};
use std::sync::Arc;

fn collectors() -> impl Iterator<Item = Arc<GarbageCollector>> {
    std::iter::once(GarbageCollector::with_config(
        Configuration::builder()
            .diagnostics(true)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .incremental_step_size(8)
            .build(),
    ))
}

fn finish(gc: &GarbageCollector) -> Result<()> {
    for _ in 0..20_000 {
        if gc.step() {
            return Ok(());
        }
    }
    Err(ristretto_classloader::Error::InternalError(
        "held rooted array blocked collection".into(),
    ))
}

fn array(gc: &Arc<GarbageCollector>, values: Vec<Value>) -> Result<Value> {
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("[Ljava/lang/Object;")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool,
            this_class,
            ..ClassFile::default()
        },
    )?;
    Ok(Value::new_object(
        gc,
        Reference::Array(ObjectArray {
            class,
            elements: values,
        }),
    ))
}

fn weak(value: &Value) -> Result<GcObjectWeak> {
    match value {
        Value::Object(Some(handle)) => Ok(handle.downgrade()),
        _ => Err(ristretto_classloader::Error::InternalError(
            "expected object".into(),
        )),
    }
}

#[test]
fn held_array_projection_allows_collection() -> Result<()> {
    for gc in collectors() {
        let child = Value::new_object(&gc, Reference::ByteArray(vec![42i8]));
        let child_weak = weak(&child)?;
        let source = array(&gc, vec![child])?;
        let (_, guard) = source.as_class_vec_mut()?;
        for _ in 0..3 {
            drop(Value::new_object(&gc, Reference::ByteArray(vec![7i8])));
            gc.collect();
            finish(&gc)?;
            assert!(
                child_weak.upgrade().is_some(),
                "certified slice lost its child"
            );
            assert_eq!(gc.statistics()?.live_objects, 2);
            assert_eq!(guard.len(), 1);
        }
        gc.collect();
        finish(&gc)?;
        gc.collect_young();
        finish(&gc)?;
        drop(guard);
        drop(source);
        gc.stop()?;
        assert!(child_weak.upgrade().is_none());
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn array_replacements_and_nested_escapes_release_obsolete_roots() -> Result<()> {
    for gc in collectors() {
        let child = Value::new_object(&gc, Reference::ByteArray(vec![42i8]));
        let child_weak = weak(&child)?;
        let source = array(&gc, vec![child])?;
        let (_, mut guard) = source.as_class_vec_mut()?;
        let replacement = Value::new_object(&gc, Reference::IntArray(vec![17]));
        let replacement_weak = weak(&replacement)?;
        let escaped = std::mem::replace(guard.first_mut().expect("element"), replacement);
        gc.collect();
        finish(&gc)?;
        assert!(child_weak.upgrade().is_some());
        assert!(replacement_weak.upgrade().is_some());
        assert_eq!(&*escaped.as_byte_vec_ref()?, &[42]);
        drop(escaped);
        drop(guard);
        for _ in 0..3 {
            gc.collect();
            finish(&gc)?;
        }
        assert!(
            child_weak.upgrade().is_none(),
            "replaced Value retained its old root"
        );
        assert!(replacement_weak.upgrade().is_some());
        let (_, mut guard) = source.as_class_vec_mut()?;
        assert_eq!(&*guard.first().expect("element").as_int_vec_ref()?, &[17]);
        assert_eq!(gc.statistics()?.live_objects, 2);
        *guard.first_mut().expect("element") = Value::Object(None);
        drop(guard);
        for _ in 0..3 {
            gc.collect();
            finish(&gc)?;
        }
        assert!(replacement_weak.upgrade().is_none());
        assert_eq!(gc.statistics()?.live_objects, 1);
        drop(source);
        gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

fn conditional_instance(gc: &Arc<GarbageCollector>, target: Value) -> Result<Value> {
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("java/lang/ref/WeakReference")?;
    let name_index = constant_pool.add_utf8("referent")?;
    let descriptor_index = constant_pool.add_utf8("Ljava/lang/Object;")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool,
            this_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                field_type: FieldType::Object("java/lang/Object".into()),
                attributes: vec![],
            }],
            ..ClassFile::default()
        },
    )?;
    let mut object = Object::new(class)?;
    object.set_value_at_slot(0, target)?;
    Ok(Value::new_object(gc, Reference::Object(object)))
}

#[test]
fn rooted_array_targets_still_process_conditional_references() -> Result<()> {
    for gc in collectors() {
        let target = Value::new_object(&gc, Reference::ByteArray(vec![42i8]));
        let target_weak = weak(&target)?;
        let reference = conditional_instance(&gc, target)?;
        let reference_weak = weak(&reference)?;
        let expected = match &reference {
            Value::Object(Some(owner)) => owner.identity(),
            _ => {
                return Err(ristretto_classloader::Error::InternalError(
                    "expected reference".into(),
                ));
            }
        };
        let source = array(&gc, vec![reference])?;
        let (_, guard) = source.as_class_vec_mut()?;
        for _ in 0..3 {
            gc.collect();
            finish(&gc)?;
        }
        assert!(reference_weak.upgrade().is_some());
        assert!(
            target_weak.upgrade().is_none(),
            "conditional target was strengthened"
        );
        let (header, root_slot) = gc
            .take_pending_flat_reference()
            .expect("conditional owner enqueued");
        let pending = GcObject::from_owned_root(&gc, header, root_slot);
        assert_eq!(pending.identity(), expected);
        assert!(
            !gc.has_pending_references(),
            "duplicate conditional delivery"
        );
        assert!(matches!(
            pending.as_object_view()?.value_at_slot(0)?,
            Value::Object(None)
        ));
        drop(pending);
        drop(guard);
        drop(source);
        gc.stop()?;
        assert!(reference_weak.upgrade().is_none());
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn rooted_array_foreign_fields_keep_source_heap_protection() -> Result<()> {
    for gc in collectors() {
        let source_gc = GarbageCollector::new();
        let child = Value::new_object(&source_gc, Reference::ByteArray(vec![42i8]));
        let child_weak = weak(&child)?;
        let owner = array(&gc, vec![child])?;
        let (_, mut guard) = owner.as_class_vec_mut()?;
        for _ in 0..3 {
            source_gc.collect_full()?;
            gc.collect();
            finish(&gc)?;
            assert!(child_weak.upgrade().is_some());
        }
        *guard.first_mut().expect("foreign child") = Value::Object(None);
        drop(guard);
        for _ in 0..3 {
            source_gc.collect_full()?;
            gc.collect();
            finish(&gc)?;
        }
        assert!(child_weak.upgrade().is_none());
        drop(owner);
        gc.stop()?;
        source_gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
        assert_eq!(source_gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn transferring_a_raw_frame_root_keeps_its_object_live_until_release() -> Result<()> {
    let gc = GarbageCollector::new();
    let Value::Object(Some(handle)) =
        Value::try_new_object(&gc, Reference::IntArray(vec![17, 42]))?
    else {
        panic!("allocated array must have an object handle");
    };
    let witness = handle.downgrade();
    let alias = witness.clone();
    assert!(witness.refers_to(&handle));
    let (header, slot) = handle.into_raw_root();
    gc.collect_full()?;
    let recovered = GcObject::from_owned_root(&gc, header, slot);
    let upgraded = witness
        .upgrade()
        .expect("raw frame root kept the array alive");
    assert!(recovered.ptr_eq(&upgraded));
    assert_eq!(recovered.as_reference()?.as_int_vec_ref()?, &[17, 42]);
    alias.clear();
    assert!(witness.is_cleared());
    assert!(!witness.refers_to(&recovered));
    assert!(witness.upgrade().is_none());
    let last = recovered.downgrade();
    drop((recovered, upgraded));
    gc.collect_full()?;
    assert!(last.is_cleared());
    assert!(last.upgrade().is_none());
    drop(gc);
    last.clear();
    assert!(last.is_cleared());
    Ok(())
}

#[test]
fn numeric_handles_root_live_arrays_only_in_their_own_collector() -> Result<()> {
    let gc = GarbageCollector::new();
    let other = GarbageCollector::new();
    let Value::Object(Some(array)) = Value::try_new_object(&gc, Reference::from(vec![11i8, -3]))?
    else {
        panic!("expected byte array");
    };
    let handle = array.as_handle_i64();
    let weak = array.downgrade();
    assert_ne!(handle, 0);
    assert_eq!(array.as_handle_i64(), handle);
    assert!(GcObject::from_handle_rooted(&other, handle).is_none());
    let owner = GcObject::from_handle_rooted(&gc, handle).expect("live handle");
    assert_eq!(owner.identity(), array.identity());
    drop(array);
    gc.collect_full()?;
    let bytes = Value::Object(Some(owner));
    assert_eq!(&*bytes.as_byte_vec_ref()?, &[11i8, -3]);
    assert!(weak.upgrade().is_some());
    drop(bytes);
    gc.collect_full()?;
    assert!(weak.upgrade().is_none());
    assert!(GcObject::from_handle_rooted(&gc, handle).is_none());
    Ok(())
}
