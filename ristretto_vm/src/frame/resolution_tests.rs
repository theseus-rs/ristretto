#![expect(
    clippy::panic_in_result_fn,
    clippy::indexing_slicing,
    reason = "test fixtures and assertions validate known call shapes"
)]

//! Exercise cold resolution and synchronous dispatch through the instruction dispatcher.

use super::*;
use crate::Error::JavaError;
use crate::JavaError::{
    AbstractMethodError, IllegalAccessError, IncompatibleClassChangeError, NullPointerException,
};
use crate::instruction::resolve_method_ref;
use crate::method_ref_cache::InvokeKind;
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, ConstantPool, FieldAccessFlags, MethodAccessFlags,
};
use ristretto_classloader::Object;

const DESCRIPTOR: &str = "(JD)J";

fn target(name: &str, flags: Option<MethodAccessFlags>, interface: bool) -> Result<Arc<Class>> {
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class(name)?;
    let name_index = constant_pool.add_utf8("m")?;
    let descriptor_index = constant_pool.add_utf8(DESCRIPTOR)?;
    Class::from(
        None,
        ClassFile {
            constant_pool,
            this_class,
            access_flags: if interface {
                ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT
            } else {
                ClassAccessFlags::PUBLIC
            },
            methods: flags
                .map(|access_flags| ristretto_classfile::Method {
                    access_flags,
                    name_index,
                    descriptor_index,
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            ..Default::default()
        },
    )
    .map_err(Into::into)
}

fn caller(thread: &Arc<Thread>, target: &Arc<Class>) -> Result<(Frame, u16)> {
    let mut constant_pool = ConstantPool::default();
    // Deliberately use the same caller name and CP layout for distinct class identities.
    let this_class = constant_pool.add_class("SameCallerName")?;
    let target_index = constant_pool.add_class(target.name())?;
    let index = if target.is_interface() {
        constant_pool.add_interface_method_ref(target_index, "m", DESCRIPTOR)?
    } else {
        constant_pool.add_method_ref(target_index, "m", DESCRIPTOR)?
    };
    let name_index = constant_pool.add_utf8("caller")?;
    let descriptor_index = constant_pool.add_utf8("()V")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool,
            this_class,
            methods: vec![ristretto_classfile::Method {
                name_index,
                descriptor_index,
                ..Default::default()
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("caller", "()V")?;
    Ok((Frame::new(&Arc::downgrade(thread), &class, &method), index))
}

fn arguments(vm: &crate::VM, receiver: Option<&Arc<Class>>) -> Result<OperandStack> {
    let mut stack = OperandStack::with_max_size(4);
    if let Some(receiver) = receiver {
        stack.push(Value::from_object(
            vm.garbage_collector(),
            Object::new(receiver.clone())?,
        ))?;
    }
    stack.push_long(17)?;
    stack.push_double(2.0)?;
    Ok(stack)
}

async fn dispatch(
    frame: &Frame,
    stack: &mut OperandStack,
    instruction: Instruction,
    sync: bool,
) -> Result<MethodCall> {
    let result = frame.process_reference(stack, &instruction)?;
    let result = match result {
        InstructionResult::Sync(result) => {
            assert!(sync, "unexpected cache hit");
            result
        }
        InstructionResult::Async(instruction) => {
            assert!(!sync, "resolved invocation must finish synchronously");
            frame.process_async(stack, &instruction).await?
        }
    };
    let ExecutionResult::Call(mut call) = result else {
        panic!("expected method call");
    };
    if sync {
        let CallParameters::Stack(count) = call.parameters else {
            panic!("cached call must defer argument transfer");
        };
        assert_eq!(stack.len(), count);
        call.parameters = stack.drain_values(count)?.collect::<Vec<_>>().into();
    }
    assert!(stack.is_empty());
    assert!(call.has_return_type);
    let parameters = call.parameters.as_values(None)?;
    assert_eq!(
        parameters[parameters.len() - 2..],
        [Value::Long(17), Value::Double(2.0)]
    );
    Ok(call)
}

#[tokio::test]
async fn caller_identity_shared_records_and_invocation_kind() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let a = target(
        "StaticA",
        Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC),
        false,
    )?;
    let b = target(
        "StaticB",
        Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC),
        false,
    )?;
    thread.register_class(a.clone()).await?;
    thread.register_class(b.clone()).await?;
    let (first, index) = caller(&thread, &a)?;
    let (second, other_index) = caller(&thread, &b)?;
    assert_eq!(index, other_index);
    for (frame, expected) in [(&first, &a), (&second, &b)] {
        for sync in [false, true] {
            let call = dispatch(
                frame,
                &mut arguments(&vm, None)?,
                Instruction::Invokestatic(index),
                sync,
            )
            .await?;
            assert!(Arc::ptr_eq(&call.class, expected));
            assert_eq!(call.parameters.as_values(None)?.len(), 2);
        }
        // Static resolution cannot validate the same CP index for non-static bytecodes.
        for kind in [
            InvokeKind::Virtual,
            InvokeKind::Special,
            InvokeKind::Interface,
        ] {
            assert!(matches!(
                resolve_method_ref(frame, index, kind).await,
                Err(JavaError(IncompatibleClassChangeError(_)))
            ));
        }
    }
    let another_frame = Frame::new(&Arc::downgrade(&thread), first.class(), first.method());
    let one = resolve_method_ref(&first, index, InvokeKind::Static).await?;
    let two = resolve_method_ref(&another_frame, index, InvokeKind::Static).await?;
    assert!(Arc::ptr_eq(&one, &two));
    Ok(())
}

#[tokio::test]
async fn receiver_identity_polymorphism_and_overflow() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let object = thread.class("java/lang/Object").await?;
    let base = target("VirtualBase", Some(MethodAccessFlags::PUBLIC), false)?;
    base.set_parent(Some(object))?;
    base.finalize_field_layout()?;
    thread.register_class(base.clone()).await?;
    let (frame, index) = caller(&thread, &base)?;
    let mut receivers = Vec::new();
    for _ in 0..=crate::method_ref_cache::ReceiverCache::CAPACITY {
        // These classes are deliberately unregistered and have identical names. Dispatch must
        // use the object's class, and may never reload it or accept a name-only guard.
        let receiver = target("SameReceiverName", Some(MethodAccessFlags::PUBLIC), false)?;
        receiver.set_parent(Some(base.clone()))?;
        let call = dispatch(
            &frame,
            &mut arguments(&vm, Some(&receiver))?,
            Instruction::Invokevirtual(index),
            false,
        )
        .await?;
        assert!(Arc::ptr_eq(&call.class, &receiver));
        receivers.push(receiver);
    }
    for (slot, receiver) in receivers.iter().enumerate().rev() {
        let call = dispatch(
            &frame,
            &mut arguments(&vm, Some(receiver))?,
            Instruction::Invokevirtual(index),
            slot < crate::method_ref_cache::ReceiverCache::CAPACITY,
        )
        .await?;
        assert!(Arc::ptr_eq(&call.class, receiver));
    }
    // The same CP entry can also be used by invokespecial, which must select the base
    // implementation rather than borrowing the invokevirtual receiver target.
    for sync in [false, true] {
        let call = dispatch(
            &frame,
            &mut arguments(&vm, Some(&receivers[0]))?,
            Instruction::Invokespecial(index),
            sync,
        )
        .await?;
        assert!(Arc::ptr_eq(&call.class, &base));
    }
    assert!(matches!(
        resolve_method_ref(&frame, index, InvokeKind::Static).await,
        Err(JavaError(IncompatibleClassChangeError(_)))
    ));

    let mut stack = OperandStack::with_max_size(3);
    stack.push_object(None)?;
    stack.push_long(17)?;
    stack.push_double(2.0)?;
    assert!(matches!(
        frame.process_reference(&mut stack, &Instruction::Invokevirtual(index)),
        Err(JavaError(NullPointerException(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn special_intrinsics_follow_selected_superclass_on_cold_and_cached_calls() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let object = thread.class("java/lang/Object").await?;
    for overrides in [false, true] {
        let mut definition = target("HashCodeParent", None, false)?.class_file().clone();
        if overrides {
            let name_index = definition.constant_pool.add_utf8("hashCode")?;
            let descriptor_index = definition.constant_pool.add_utf8("()I")?;
            definition.methods.push(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                ..Default::default()
            });
        }
        let parent = Class::from(None, definition)?;
        parent.set_parent(Some(object.clone()))?;
        let (mut frame, _) = caller(&thread, &object)?;
        frame.class().set_parent(Some(parent.clone()))?;
        let pool = Arc::get_mut(frame.class_mut())
            .expect("unique caller")
            .constant_pool_mut();
        let object_index = pool.add_class(object.name())?;
        let index = pool.add_method_ref(object_index, "hashCode", "()I")?;
        let instruction = Instruction::Invokespecial(index);
        for cached in [false, true] {
            let mut stack = OperandStack::with_max_size(1);
            stack.push(Value::from_object(
                vm.garbage_collector(),
                Object::new(frame.class().clone())?,
            ))?;
            let result = frame.process_reference(&mut stack, &instruction)?;
            let result = match result {
                InstructionResult::Sync(result) => {
                    assert!(cached);
                    result
                }
                InstructionResult::Async(instruction) => {
                    assert!(!cached);
                    frame.process_async(&mut stack, &instruction).await?
                }
            };
            let ExecutionResult::Call(call) = result else {
                panic!("expected method call");
            };
            let expected = if overrides { &parent } else { &object };
            assert!(Arc::ptr_eq(&call.class, expected));
            let IntrinsicBinding::Resolved(intrinsic) = call.intrinsic else {
                panic!("selected intrinsic must be cached");
            };
            assert_eq!(intrinsic.is_some(), !overrides);
        }
    }
    Ok(())
}

#[tokio::test]
async fn special_conflicts_check_null_before_selection_on_cold_and_cached_calls() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let first = target("FirstDefault", Some(MethodAccessFlags::PUBLIC), true)?;
    let second = target("SecondDefault", Some(MethodAccessFlags::PUBLIC), true)?;
    thread.register_class(first.clone()).await?;
    thread.register_class(second.clone()).await?;
    let mut combined = target("CombinedDefaults", None, true)?.class_file().clone();
    for interface in [&first, &second] {
        combined
            .interfaces
            .push(combined.constant_pool.add_class(interface.name())?);
    }
    let combined = Class::from(None, combined)?;
    thread.register_class(combined.clone()).await?;
    let receiver = target("SpecialReceiver", Some(MethodAccessFlags::PUBLIC), false)?;
    receiver.set_interfaces(vec![combined.clone()])?;
    let (frame, index) = caller(&thread, &combined)?;
    let instruction = Instruction::Invokespecial(index);

    // Resolution succeeds even for a null receiver. Both cold and cached dispatch
    // must report NPE before checking the conflicting defaults at execution time.
    for cached in [false, true] {
        let mut stack = OperandStack::with_max_size(3);
        stack.push_object(None)?;
        stack.push_long(17)?;
        stack.push_double(2.0)?;
        let result = if cached {
            frame.process_reference(&mut stack, &instruction)
        } else {
            frame
                .process_async(&mut stack, &instruction)
                .await
                .map(InstructionResult::Sync)
        };
        assert!(matches!(result, Err(JavaError(NullPointerException(_)))));

        let result = frame
            .process_async(&mut arguments(&vm, Some(&receiver))?, &instruction)
            .await;
        assert!(matches!(
            result,
            Err(JavaError(IncompatibleClassChangeError(_)))
        ));
        let result = frame.process_reference(&mut arguments(&vm, Some(&receiver))?, &instruction);
        assert!(matches!(
            result,
            Err(JavaError(IncompatibleClassChangeError(_)))
        ));
    }
    Ok(())
}

#[tokio::test]
async fn private_receiver_methods_do_not_override_virtual_targets() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let object = thread.class("java/lang/Object").await?;
    let base = target("VirtualBase", Some(MethodAccessFlags::PUBLIC), false)?;
    base.set_parent(Some(object))?;
    base.finalize_field_layout()?;
    thread.register_class(base.clone()).await?;
    let private = target("PrivateReceiver", Some(MethodAccessFlags::PRIVATE), false)?;
    private.set_parent(Some(base.clone()))?;
    let child = target("PrivateChild", None, false)?;
    child.set_parent(Some(private.clone()))?;
    let (frame, index) = caller(&thread, &base)?;
    for receiver in [&private, &child] {
        for sync in [false, true] {
            let call = dispatch(
                &frame,
                &mut arguments(&vm, Some(receiver))?,
                Instruction::Invokevirtual(index),
                sync,
            )
            .await?;
            assert!(Arc::ptr_eq(&call.class, &base));
        }
    }
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises default, override, private, static, overflow, and rejected interface targets"
)]
async fn interface_default_override_and_rejected_targets() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let interface = target("DefaultInterface", Some(MethodAccessFlags::PUBLIC), true)?;
    thread.register_class(interface.clone()).await?;
    let mut child_definition = target("ChildInterface", None, true)?.class_file().clone();
    child_definition
        .interfaces
        .push(child_definition.constant_pool.add_class(interface.name())?);
    let child_interface = Class::from(None, child_definition)?;
    thread.register_class(child_interface.clone()).await?;
    let (frame, index) = caller(&thread, &child_interface)?;
    let defaults = target("DefaultReceiver", None, false)?;
    defaults.set_interfaces(vec![child_interface.clone()])?;
    let overrides = target("OverrideReceiver", Some(MethodAccessFlags::PUBLIC), false)?;
    overrides.set_interfaces(vec![child_interface.clone()])?;
    let private = target("PrivateReceiver", Some(MethodAccessFlags::PRIVATE), false)?;
    private.set_interfaces(vec![child_interface.clone()])?;
    let private_child = target("PrivateChild", None, false)?;
    private_child.set_parent(Some(private.clone()))?;
    let extra_receivers: Vec<Arc<Class>> = (0..crate::method_ref_cache::ReceiverCache::CAPACITY
        - 4)
        .map(|idx| {
            let extra = target(&format!("ExtraReceiver{idx}"), None, false)?;
            extra.set_interfaces(vec![child_interface.clone()])?;
            Ok(extra)
        })
        .collect::<Result<_>>()?;
    let static_receiver = target(
        "StaticReceiver",
        Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC),
        false,
    )?;
    static_receiver.set_interfaces(vec![child_interface.clone()])?;
    for (receiver, expected) in [
        (&defaults, &interface),
        (&overrides, &overrides),
        (&private, &interface),
        (&private_child, &interface),
    ]
    .into_iter()
    .chain(extra_receivers.iter().map(|extra| (extra, &interface)))
    .chain([(&static_receiver, &interface)])
    {
        for sync in [false, true] {
            // The receiver past `ReceiverCache::CAPACITY` exceeds the cache and keeps using slow selection.
            let sync = sync && !Arc::ptr_eq(receiver, &static_receiver);
            let call = dispatch(
                &frame,
                &mut arguments(&vm, Some(receiver))?,
                Instruction::Invokeinterface(index, 5),
                sync,
            )
            .await?;
            assert!(Arc::ptr_eq(&call.class, expected));
            assert_eq!(call.parameters.as_values(None)?.len(), 3);
        }
    }
    let parent_only = target("ParentOnly", None, false)?;
    parent_only.set_interfaces(vec![interface])?;
    let bad_targets = [
        (parent_only, 0),
        (
            target(
                "AbstractReceiver",
                Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT),
                false,
            )?,
            1,
        ),
        (
            target("PackageReceiver", Some(MethodAccessFlags::empty()), false)?,
            2,
        ),
        (
            target(
                "ProtectedReceiver",
                Some(MethodAccessFlags::PROTECTED),
                false,
            )?,
            2,
        ),
    ];
    for (receiver, error_kind) in bad_targets {
        // Keep cache capacity available so rejected targets would be visible if cached.
        let (frame, index) = caller(&thread, &child_interface)?;
        if error_kind != 0 {
            receiver.set_interfaces(vec![child_interface.clone()])?;
        }
        for _ in 0..2 {
            let mut stack = arguments(&vm, Some(&receiver))?;
            let result = frame
                .process_async(&mut stack, &Instruction::Invokeinterface(index, 5))
                .await;
            match error_kind {
                0 => assert!(matches!(
                    result,
                    Err(JavaError(IncompatibleClassChangeError(_)))
                )),
                1 => assert!(matches!(result, Err(JavaError(AbstractMethodError(_))))),
                _ => assert!(matches!(result, Err(JavaError(IllegalAccessError(_))))),
            }
            let resolution = resolve_method_ref(&frame, index, InvokeKind::Interface).await?;
            assert!(resolution.dispatch.get(&receiver).is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn interface_access_is_checked_before_abstractness() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let interface = target(
        "AbstractInterface",
        Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT),
        true,
    )?;
    thread.register_class(interface.clone()).await?;
    for visibility in [MethodAccessFlags::empty(), MethodAccessFlags::PROTECTED] {
        let parent = target(
            "AbstractParent",
            Some(visibility | MethodAccessFlags::ABSTRACT),
            false,
        )?;
        parent.set_interfaces(vec![interface.clone()])?;
        let receiver = target("ConcreteLeaf", None, false)?;
        receiver.set_parent(Some(parent))?;
        let (frame, index) = caller(&thread, &interface)?;
        for _ in 0..2 {
            let mut stack = arguments(&vm, Some(&receiver))?;
            let result = frame
                .process_async(&mut stack, &Instruction::Invokeinterface(index, 5))
                .await;
            assert!(matches!(result, Err(JavaError(IllegalAccessError(_)))));
            let resolution = resolve_method_ref(&frame, index, InvokeKind::Interface).await?;
            assert!(resolution.dispatch.get(&receiver).is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn cached_static_method_waits_for_initialization_and_preserves_failure() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let class = target(
        "InitializingTarget",
        Some(MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC),
        false,
    )?;
    thread.register_class(class.clone()).await?;
    class.begin_initialization(thread.id())?;
    let (frame, index) = caller(&thread, &class)?;
    dispatch(
        &frame,
        &mut arguments(&vm, None)?,
        Instruction::Invokestatic(index),
        false,
    )
    .await?;
    assert!(!class.is_initialized()?);
    let other_thread = Thread::new(&Arc::downgrade(&vm), thread.id() + 1);
    let other_frame = Frame::new(
        &Arc::downgrade(&other_thread),
        frame.class(),
        frame.method(),
    );
    let mut stack = arguments(&vm, None)?;
    assert!(matches!(
        other_frame.process_reference(&mut stack, &Instruction::Invokestatic(index))?,
        InstructionResult::Async(_)
    ));
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(20),
            other_frame.process_async(&mut stack, &Instruction::Invokestatic(index))
        )
        .await
        .is_err()
    );
    assert_eq!(stack.len(), 2);
    class.fail_initialization("test initialization failed".to_string())?;
    assert!(matches!(
        other_frame
            .process_async(&mut stack, &Instruction::Invokestatic(index))
            .await,
        Err(JavaError(crate::JavaError::NoClassDefFoundError(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn fields_have_sync_hits_and_check_static_kind() -> Result<()> {
    let (vm, thread, mut frame) = crate::test::frame().await?;
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FieldTarget")?;
    let name_index = pool.add_utf8("value")?;
    let descriptor_index = pool.add_utf8("I")?;
    let static_name_index = pool.add_utf8("staticValue")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool: pool,
            this_class,
            fields: vec![
                ristretto_classfile::Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index,
                    descriptor_index,
                    field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
                ristretto_classfile::Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                    name_index: static_name_index,
                    descriptor_index,
                    field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
            ],
            ..Default::default()
        },
    )?;
    let object_class = thread.class("java/lang/Object").await?;
    class.set_parent(Some(object_class))?;
    class.finalize_field_layout()?;
    thread.register_class(class.clone()).await?;
    let pool = Arc::get_mut(frame.class_mut())
        .expect("unique caller")
        .constant_pool_mut();
    let class_index = pool.add_class(class.name())?;
    let field_index = pool.add_field_ref(class_index, "value", "I")?;
    let static_index = pool.add_field_ref(class_index, "staticValue", "I")?;
    let object = Value::from_object(vm.garbage_collector(), Object::new(class.clone())?);
    let mut stack = OperandStack::with_max_size(2);
    for (index, is_static) in [(field_index, false), (static_index, true)] {
        let put = if is_static {
            Instruction::Putstatic(index)
        } else {
            Instruction::Putfield(index)
        };
        let get = if is_static {
            Instruction::Getstatic(index)
        } else {
            Instruction::Getfield(index)
        };
        for sync in [false, true] {
            if !is_static {
                stack.push(object.clone())?;
            }
            stack.push_int(42)?;
            match frame.process_reference(&mut stack, &put)? {
                InstructionResult::Async(instruction) => {
                    assert!(!sync);
                    frame.process_async(&mut stack, &instruction).await?;
                }
                InstructionResult::Sync(_) => assert!(sync),
            }
            if !is_static {
                stack.push(object.clone())?;
            }
            assert!(matches!(
                frame.process_reference(&mut stack, &get)?,
                InstructionResult::Sync(ExecutionResult::Continue)
            ));
            assert_eq!(stack.pop_int()?, 42);
        }
        let wrong_kind = if is_static {
            Instruction::Getfield(index)
        } else {
            Instruction::Getstatic(index)
        };
        assert!(matches!(
            frame.process_reference(&mut stack, &wrong_kind),
            Err(JavaError(IncompatibleClassChangeError(_)))
        ));
        if !is_static {
            assert!(
                !class.is_initialized()?,
                "instance field resolution must not initialize the class"
            );
        }
    }
    Ok(())
}
