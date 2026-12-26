use super::*;
use crate::{Object, Value};
use ristretto_classfile::FieldType;
use ristretto_gc::{GarbageCollector, ReferenceKind};
use std::borrow::Cow;

fn class(name: &str, parent: Option<&Arc<Class>>, field_name: &str) -> Result<Arc<Class>> {
    class_with_field(name, parent, field_name, "I")
}

fn class_with_field(
    name: &str,
    parent: Option<&Arc<Class>>,
    field_name: &str,
    descriptor: &str,
) -> Result<Arc<Class>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(name)?;
    let super_class = parent.map_or(Ok(0), |parent| pool.add_class(parent.name()))?;
    let field = ristretto_classfile::Field {
        access_flags: FieldAccessFlags::PUBLIC,
        name_index: pool.add_utf8(field_name)?,
        descriptor_index: pool.add_utf8(descriptor)?,
        field_type: FieldType::parse(descriptor)?,
        attributes: vec![],
    };
    Class::from(
        None,
        ClassFile {
            constant_pool: pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            super_class,
            fields: vec![field],
            ..Default::default()
        },
    )
}

#[test]
fn linked_layouts_are_shared_and_keep_ancestor_slots() -> Result<()> {
    let base = class("Base", None, "value")?;
    base.finalize_field_layout()?;
    let child = class("Child", Some(&base), "value")?;
    assert!(child.finalize_field_layout().is_err());
    child.set_parent(Some(base.clone()))?;
    child.finalize_field_layout()?;
    let first = child.object_field_layout()?;
    let second = child.object_field_layout()?;
    assert!(matches!(first, Cow::Borrowed(_)));
    assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
    assert_eq!(first.len(), 2);
    assert!(Arc::ptr_eq(
        first.first().expect("inherited field"),
        base.object_field_layout()?.first().expect("base field")
    ));
    let mut object = Object::new(child.clone())?;
    object.set_value_at_slot(0, Value::Int(7))?;
    object.set_value_at_slot(1, Value::Int(9))?;
    assert_eq!(object.value_in_class(&base, "value")?, Value::Int(7));
    assert_eq!(object.value("value")?, Value::Int(9));
    assert!(object.value_at_slot(2).is_err());
    assert!(object.set_value_at_slot(2, Value::Int(0)).is_err());
    child.set_parent(Some(base))?;
    child.set_interfaces(vec![])?;
    assert!(child.set_parent(None).is_err());
    assert!(
        child
            .set_interfaces(vec![class("Other", None, "other")?])
            .is_err()
    );
    Ok(())
}

#[test]
fn inherited_field_access_uses_the_declaring_slot_on_a_shadowing_instance() -> Result<()> {
    let base = class("Base", None, "value")?;
    let middle = class("Middle", Some(&base), "other")?;
    middle.set_parent(Some(base.clone()))?;
    let child = class("Child", Some(&middle), "value")?;
    child.set_parent(Some(middle.clone()))?;
    for class in [&base, &middle, &child] {
        class.finalize_field_layout()?;
    }
    let gc = GarbageCollector::new();
    for mut object in [
        Object::new(child.clone())?,
        Object::new_in(&gc, child.clone())?,
    ] {
        object.set_value_in_class(&middle, "value", Value::Int(17))?;
        object.set_value("value", Value::Int(29))?;
        assert_eq!(object.value_in_class(&base, "value")?, Value::Int(17));
        assert_eq!(object.value_in_class(&middle, "value")?, Value::Int(17));
        assert_eq!(object.value_in_class(&child, "value")?, Value::Int(29));
        assert!(object.value_in_class(&base, "other").is_err());
        assert!(
            object
                .set_value_in_class(&base, "other", Value::Int(9))
                .is_err()
        );
        assert_eq!(object.value("other")?, Value::Int(0));
    }
    Ok(())
}

#[test]
fn atomic_field_exchanges_return_the_witness_and_preserve_neighboring_slots() -> Result<()> {
    let gc = GarbageCollector::new();
    let base = class("Base", None, "value")?;
    base.finalize_field_layout()?;
    for (kind, before, after) in [
        ("Z", Value::Int(0), Value::Int(1)),
        ("B", Value::Int(-128), Value::Int(127)),
        ("C", Value::Int(0xff80), Value::Int(0xffff)),
        ("S", Value::Int(-32768), Value::Int(32767)),
        ("I", Value::Int(i32::MIN), Value::Int(i32::MAX)),
        ("J", Value::Long(i64::MIN), Value::Long(i64::MAX)),
        ("F", Value::Float(-0.125), Value::Float(0.25)),
        ("D", Value::Double(-0.125), Value::Double(0.25)),
    ] {
        let child = class_with_field("Child", Some(&base), "value", kind)?;
        child.set_parent(Some(base.clone()))?;
        child.finalize_field_layout()?;
        let root = Value::try_from_object(&gc, Object::new_in(&gc, child)?)?;
        let mut object = root.as_object_mut()?;
        object.set_value_at_slot(0, Value::Int(42))?;
        object.set_value_at_slot(1, before.clone())?;
        for expected in [&Value::Object(None), &after] {
            assert_eq!(
                object.compare_exchange_slot(1, expected, after.clone())?,
                (before.clone(), false),
                "{kind}"
            );
        }
        assert_eq!(
            object.compare_exchange_slot(1, &before, after.clone())?,
            (before, true),
            "{kind}"
        );
        assert_eq!(object.value("value")?, after);
        assert_eq!(object.value_in_class(&base, "value")?, Value::Int(42));
    }
    Ok(())
}

#[test]
fn conditional_tracing_and_native_access_share_the_declared_reference_slot() -> Result<()> {
    use JavaReferenceField::{Queue, Referent};

    let descriptor = "Ljava/lang/Object;";
    let ancestor = class_with_field("Ancestor", None, "referent", descriptor)?;
    ancestor.finalize_field_layout()?;
    for declared in [descriptor, "I"] {
        let base = class_with_field(
            "java/lang/ref/Reference",
            Some(&ancestor),
            "referent",
            declared,
        )?;
        base.set_parent(Some(ancestor.clone()))?;
        base.finalize_field_layout()?;
        let weak = class_with_field(
            "java/lang/ref/WeakReference",
            Some(&base),
            "referent",
            descriptor,
        )?;
        weak.set_parent(Some(base))?;
        weak.finalize_field_layout()?;
        let child = class_with_field(
            "Child",
            Some(&weak),
            "queue",
            "Ljava/lang/ref/ReferenceQueue;",
        )?;
        child.set_parent(Some(weak))?;
        let layout = child.object_field_layout()?;
        if declared == descriptor {
            assert_eq!(child.conditional_referent_slot(&layout)?, Some(1));
        } else {
            assert!(Object::new(child.clone()).is_err());
        }
        drop(layout);
        child.finalize_field_layout()?;
        assert!(child.java_reference_field_slot(Queue).is_err());
        if declared == descriptor {
            assert_eq!(child.java_reference_field_slot(Referent)?, 1);
            let gc = GarbageCollector::new();
            let mut object = Object::new_in(&gc, child)?;
            for (slot, marker) in [(0, 1i8), (1, 2), (2, 3)] {
                let value = Value::new_object(&gc, crate::Reference::ByteArray(vec![marker]));
                object.set_value_at_slot(slot, value)?;
            }
            let root = Value::new_object(&gc, crate::Reference::Object(object));
            gc.collect_full()?;
            gc.collect_full()?;
            let object = root.as_object_ref()?;
            assert!(object.value_at_slot(1)?.is_null());
            for (slot, marker) in [(0, 1i8), (2, 3)] {
                assert_eq!(&*object.value_at_slot(slot)?.as_byte_vec_ref()?, &[marker]);
            }
        } else {
            assert!(child.java_reference_field_slot(Referent).is_err());
            assert!(Object::new(child).is_err());
        }
    }
    Ok(())
}

#[test]
fn unlinked_layouts_follow_hierarchy_changes() -> Result<()> {
    let base = class("Base", None, "base")?;
    let child = class("Child", Some(&base), "child")?;
    assert!(matches!(child.object_field_layout()?, Cow::Owned(_)));
    assert_eq!(child.object_field_layout()?.len(), 1);
    child.set_parent(Some(base.clone()))?;
    assert_eq!(child.object_field_layout()?.len(), 2);
    assert!(child.finalize_field_layout().is_err());
    base.finalize_field_layout()?;
    child.finalize_field_layout()?;
    assert!(matches!(child.object_field_layout()?, Cow::Borrowed(_)));
    Ok(())
}

#[test]
fn verification_is_cached_and_invalidated_by_constant_pool_mutation() -> Result<()> {
    let definition = ClassFile::from_bytes(include_bytes!("../../../classes/Minimum.class"))?;
    let mut class = Class::from(None, definition)?;
    assert!(class.verify_cached().is_ok());
    assert!(class.verification.get().is_some());
    let class = Arc::get_mut(&mut class).expect("unique class");
    let index = class.constant_pool_mut().add(Constant::Class(u16::MAX))?;
    assert!(class.verification.get().is_none());
    assert!(class.verify_cached().is_err());
    assert_eq!(class.verify_cached(), class.verify_cached());
    // Repairing the definition must also discard the cached failure.
    let name_index = class.constant_pool_mut().add_utf8("Other")?;
    class
        .constant_pool_mut()
        .set(index, Constant::Class(name_index))?;
    assert!(class.verification.get().is_none());
    assert!(class.verify_cached().is_ok());
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn concurrent_layout_finalization_preserves_shared_storage() -> Result<()> {
    let base = class("Base", None, "base")?;
    base.finalize_field_layout()?;
    let child = class("Child", Some(&base), "child")?;
    child.set_parent(Some(base))?;
    std::thread::scope(|scope| -> Result<()> {
        let handles = std::iter::repeat_with(|| {
            let child = &child;
            scope.spawn(move || child.finalize_field_layout())
        })
        .take(8)
        .collect::<Vec<_>>();
        for handle in handles {
            handle.join().expect("layout thread must finish")?;
        }
        Ok(())
    })?;
    assert_eq!(child.object_field_layout()?.len(), 2);
    assert!(child.set_parent(None).is_err());
    Ok(())
}

#[test]
fn linked_reference_classes_keep_the_nearest_kind_and_its_classfile_version() -> Result<()> {
    let ordinary = class("Ordinary", None, "referent")?;
    ordinary.finalize_field_layout()?;
    assert_eq!(ordinary.reference_kind()?, None);
    for (version, expected) in [
        (ristretto_classfile::JAVA_8, ReferenceKind::PhantomRetained),
        (ristretto_classfile::JAVA_17, ReferenceKind::Phantom),
    ] {
        let mut definition = class("java/lang/ref/PhantomReference", None, "referent")?
            .class_file()
            .clone();
        definition.version = version;
        let phantom = Class::from(None, definition)?;
        phantom.finalize_field_layout()?;
        let child = class("Child", Some(&phantom), "referent")?;
        child.set_parent(Some(ordinary.clone()))?;
        assert_eq!(child.reference_kind()?, None);
        child.set_parent(Some(phantom))?;
        assert_eq!(child.reference_kind()?, Some(expected));
        child.finalize_field_layout()?;
        assert_eq!(child.reference_kind()?, Some(expected));
        let weak = class("java/lang/ref/WeakReference", Some(&child), "other")?;
        weak.set_parent(Some(child))?;
        weak.finalize_field_layout()?;
        assert_eq!(weak.reference_kind()?, Some(ReferenceKind::Weak));
    }
    Ok(())
}

fn class_with_finalize(
    name: &str,
    parent: Option<&Arc<Class>>,
    flags: MethodAccessFlags,
    code: Vec<ristretto_classfile::attributes::Instruction>,
) -> Result<Arc<Class>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(name)?;
    let super_class = parent.map_or(Ok(0), |parent| pool.add_class(parent.name()))?;
    let name_index = pool.add_utf8("finalize")?;
    let descriptor_index = pool.add_utf8("()V")?;
    let code_name_index = pool.add_utf8("Code")?;
    let method = ristretto_classfile::Method {
        access_flags: flags,
        name_index,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_name_index,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    Class::from(
        None,
        ClassFile {
            constant_pool: pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            super_class,
            methods: vec![method],
            ..Default::default()
        },
    )
}

#[test]
fn empty_finalize_methods_are_not_treated_as_finalizers() -> Result<()> {
    use ristretto_classfile::attributes::Instruction;

    let object = class("java/lang/Object", None, "dummy")?;
    object.finalize_field_layout()?;

    // Enum-style empty `protected final void finalize() {}`
    let empty_enum = class_with_finalize(
        "java/lang/Enum",
        Some(&object),
        MethodAccessFlags::PROTECTED | MethodAccessFlags::FINAL,
        vec![Instruction::Return],
    )?;
    assert!(!empty_enum.declares_finalizer());
    empty_enum.set_parent(Some(object.clone()))?;
    assert!(!empty_enum.instance_layout()?.has_finalizer);
    empty_enum.finalize_field_layout()?;
    assert_eq!(empty_enum.has_finalizer_fast(), Some(false));

    // Synchronized empty finalize() is conservatively treated as non-empty.
    let sync_fin = class_with_finalize(
        "SyncFinalizer",
        Some(&object),
        MethodAccessFlags::PROTECTED | MethodAccessFlags::SYNCHRONIZED,
        vec![Instruction::Return],
    )?;
    assert!(sync_fin.declares_finalizer());
    sync_fin.set_parent(Some(object.clone()))?;
    sync_fin.finalize_field_layout()?;
    assert_eq!(sync_fin.has_finalizer_fast(), Some(true));

    // Real non-empty finalize() sets has_finalizer = true, and an empty subclass override clears it.
    let real_fin = class_with_finalize(
        "RealFinalizer",
        Some(&object),
        MethodAccessFlags::PROTECTED,
        vec![Instruction::Nop, Instruction::Return],
    )?;
    assert!(real_fin.declares_finalizer());
    real_fin.set_parent(Some(object))?;
    assert!(real_fin.instance_layout()?.has_finalizer);
    real_fin.finalize_field_layout()?;
    assert_eq!(real_fin.has_finalizer_fast(), Some(true));

    let suppressed = class_with_finalize(
        "SuppressedFinalizer",
        Some(&real_fin),
        MethodAccessFlags::PROTECTED,
        vec![Instruction::Return],
    )?;
    assert!(!suppressed.declares_finalizer());
    suppressed.set_parent(Some(real_fin))?;
    assert!(!suppressed.instance_layout()?.has_finalizer);
    suppressed.finalize_field_layout()?;
    assert_eq!(suppressed.has_finalizer_fast(), Some(false));
    Ok(())
}
