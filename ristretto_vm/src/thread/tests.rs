use super::{
    ExecutionBoundary, INSTRUCTION_YIELD_COUNT, InterpreterExit, JavaStack, MonitorGuard,
    STACK_OVERFLOW_RESERVE_SLOTS, Thread,
};
use crate::Error::InternalError;
use crate::JavaError::StackOverflowError;
use crate::configuration::{DEFAULT_MAX_JAVA_STACK_SIZE, JAVA_STACK_SLOT_SIZE, VerifyMode};
use crate::frame::{CallParameters, ExecutionResult, FrameState, MethodCall};
use crate::{ConfigurationBuilder, Frame, IntrinsicMethod, Result, VM};
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{
    CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags,
};
use ristretto_classloader::{Class, ClassPath, Method, Object, Value};
use ristretto_gc::GarbageCollector;
use ristretto_intrinsics::get_monitor_id;
use ristretto_types::Assignable;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

#[test]
fn test_instruction_yield_count_is_thread_based() {
    let thread = Thread::new(&Weak::new(), 1);
    let other_thread = Thread::new(&Weak::new(), 2);

    for _ in 1..INSTRUCTION_YIELD_COUNT {
        assert!(!thread.record_instruction());
    }
    assert!(thread.record_instruction());

    assert!(!other_thread.record_instruction());
    assert!(!thread.record_instruction());
}

#[test]
fn test_instruction_budget_matches_individual_accounting() {
    for start in [0, 4093, 4095, u32::MAX - 2] {
        let actual = Thread::new(&Weak::new(), 1);
        let reference = Thread::new(&Weak::new(), 2);
        actual
            .instruction_yield_count
            .store(start, Ordering::Relaxed);
        reference
            .instruction_yield_count
            .store(start, Ordering::Relaxed);
        for size in [0, 1, 17, 256, 9, 4096, 256, 4096] {
            {
                let mut budget = actual.instruction_budget();
                for _ in 0..size {
                    let should_yield = budget.record();
                    assert_eq!(should_yield, reference.record_instruction());
                    if should_yield {
                        break;
                    }
                }
            }
            assert_eq!(actual.instruction_count(), reference.instruction_count());
        }
    }
}

#[tokio::test]
async fn test_interrupt() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");

    assert!(!thread.is_interrupted(false));
    thread.interrupt();
    assert!(thread.is_interrupted(false));

    // Clear the interrupt flag
    assert!(thread.is_interrupted(true));
    assert!(!thread.is_interrupted(false));
    Ok(())
}

#[tokio::test]
async fn test_park() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let start_time = std::time::Instant::now();
    thread.park(false, 100_000_000).await?;
    let elapsed_time = start_time.elapsed();
    assert!(elapsed_time >= Duration::from_millis(100));
    Ok(())
}

#[tokio::test]
async fn test_park_interrupted() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    thread.interrupt();
    let mut park = std::pin::pin!(thread.park(false, 100_000_000));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    // An interrupted park must complete without yielding, regardless of scheduler delays.
    let std::task::Poll::Ready(result) = park.as_mut().poll(&mut context) else {
        panic!("interrupted park should return immediately");
    };
    result?;
    assert!(thread.is_interrupted(false));
    Ok(())
}

#[tokio::test]
async fn test_unpark() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    thread.unpark();
    Ok(())
}

#[tokio::test]
async fn test_sleep_completes_accurately_and_wakes_on_interrupt() {
    let thread = Arc::new(Thread::new(&Weak::new(), 77));
    let start = std::time::Instant::now();
    let interrupted = thread.sleep(Duration::from_millis(12)).await;
    assert!(!interrupted);
    assert!(start.elapsed() >= Duration::from_millis(12));

    // Interruption during a long sleep must wake promptly without waiting for the timer.
    let sleeper = Arc::clone(&thread);
    let handle = tokio::spawn(async move { sleeper.sleep(Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(5)).await;
    let interrupt_start = std::time::Instant::now();
    thread.interrupt();
    let was_interrupted = handle.await.expect("sleep task");
    assert!(was_interrupted);
    assert!(interrupt_start.elapsed() < Duration::from_secs(1));
}

fn classes_jar_path() -> PathBuf {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cargo_manifest
        .join("../")
        .join("classes")
        .join("classes.jar")
}

fn classes_jar_class_path() -> ClassPath {
    let classes_jar_path = classes_jar_path();
    ClassPath::from(&[classes_jar_path])
}

async fn test_vm() -> Result<Arc<VM>> {
    let class_path = classes_jar_class_path();
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .build()?;
    VM::new(configuration).await
}

async fn interpreted_test_thread() -> Result<(Arc<VM>, Arc<Thread>)> {
    let gc_configuration = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
    let garbage_collector = GarbageCollector::with_config(gc_configuration);
    let configuration = ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(VerifyMode::None)
        .garbage_collector(garbage_collector)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 1);
    Ok((vm, thread))
}

#[expect(clippy::too_many_lines)]
async fn recursive_test_class(thread: &Arc<Thread>) -> Result<Arc<Class>> {
    let mut constant_pool = ConstantPool::default();
    let super_class = constant_pool.add_class("java/lang/Object")?;
    let this_class = constant_pool.add_class("InterpreterRecursionTest")?;
    let stack_overflow_error = constant_pool.add_class("java/lang/StackOverflowError")?;
    let arithmetic_exception = constant_pool.add_class("java/lang/ArithmeticException")?;
    let code_index = constant_pool.add_utf8("Code")?;
    let recurse_name_index = constant_pool.add_utf8("recurse")?;
    let recurse_descriptor_index = constant_pool.add_utf8("(I)I")?;
    let recurse_ref = constant_pool.add_method_ref(this_class, "recurse", "(I)I")?;
    let catch_name_index = constant_pool.add_utf8("catchOverflow")?;
    let catch_descriptor_index = constant_pool.add_utf8("()I")?;
    let catch_arithmetic_name_index = constant_pool.add_utf8("catchArithmetic")?;
    let oversized_name_index = constant_pool.add_utf8("oversized")?;
    let void_descriptor_index = constant_pool.add_utf8("()V")?;

    let recurse = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: recurse_name_index,
        descriptor_index: recurse_descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 1,
            code: vec![
                Instruction::Iload_0,
                Instruction::Ifeq(12),
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Isub,
                Instruction::Invokestatic(recurse_ref),
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
                Instruction::Iconst_0,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let catch_overflow = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: catch_name_index,
        descriptor_index: catch_descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 1,
            max_locals: 0,
            code: vec![
                Instruction::Sipush(1_000),
                Instruction::Invokestatic(recurse_ref),
                Instruction::Ireturn,
                Instruction::Pop,
                Instruction::Iconst_m1,
                Instruction::Ireturn,
            ],
            exception_table: vec![ExceptionTableEntry {
                range_pc: 0..7,
                handler_pc: 7,
                catch_type: stack_overflow_error,
            }],
            attributes: Vec::new(),
        }],
    };
    let catch_arithmetic = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: catch_arithmetic_name_index,
        descriptor_index: catch_descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 0,
            code: vec![
                Instruction::Iconst_1,
                Instruction::Iconst_0,
                Instruction::Idiv,
                Instruction::Ireturn,
                Instruction::Pop,
                Instruction::Bipush(42),
                Instruction::Ireturn,
            ],
            exception_table: vec![ExceptionTableEntry {
                range_pc: 0..4,
                handler_pc: 4,
                catch_type: arithmetic_exception,
            }],
            attributes: Vec::new(),
        }],
    };
    let oversized = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: oversized_name_index,
        descriptor_index: void_descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 128,
            max_locals: 0,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    let class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            methods: vec![recurse, catch_overflow, catch_arithmetic, oversized],
            ..Default::default()
        },
    )?;
    thread.register_class(class.clone()).await?;
    Ok(class)
}

#[tokio::test]
async fn test_configured_java_stack_limit() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .interpreted(true)
        .max_java_stack_size(16_384 * JAVA_STACK_SLOT_SIZE + 3)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 1);

    assert_eq!(16_384, thread.stack.read().max_slots);
    Ok(())
}

#[tokio::test]
async fn test_batch_stops_at_call() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let mut state = FrameState::default();
    state.reset(&class, &method, [Value::Int(10)])?;

    assert_eq!(
        ExecutionResult::Call(MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Unresolved,
            class,
            method,
            parameters: vec![Value::Int(9)].into(),
            has_return_type: true,
        }),
        frame.execute_batch(&thread, &mut state).await?
    );
    assert_eq!(7, frame.program_counter());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_synchronous_trampoline_crosses_calls_and_returns() -> Result<()> {
    let (vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    // Resolve the self-call and initialize its class through the ordinary slow path.
    assert_eq!(
        Some(Value::Int(1)),
        thread.execute(&class, &method, &[Value::Int(1)]).await?
    );
    let call = MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Unresolved,
        class,
        method,
        parameters: vec![Value::Int(3)].into(),
        has_return_type: false,
    };
    thread.stack.write().push_interpreted(&thread, &vm, call)?;
    let count = thread.instruction_count();
    assert!(matches!(
        thread.run_sync_interpreter(&vm, 0)?,
        InterpreterExit::Completed(Some(Value::Int(3)))
    ));
    // Nine bytecodes per recursive frame and four in the base case, with no replay.
    assert_eq!(31, thread.instruction_count().wrapping_sub(count));
    assert!(thread.frames()?.is_empty());
    assert_eq!(0, thread.stack.read().used_slots);
    #[cfg(feature = "execution-profile")]
    {
        let profile = vm.execution_profile();
        let method = profile
            .methods
            .iter()
            .find(|m| m.class == "InterpreterRecursionTest" && m.name == "recurse")
            .expect("recursive method coverage");
        assert_eq!(
            method.interpreter_entries, 6,
            "both dispatch and fast frame pushes must count"
        );
        assert_eq!(method.compiled_entries, 0);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_interpreted_target_cache_preserves_intrinsics_and_synchronization() -> Result<()> {
    let (vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    let mut call = MethodCall {
        intrinsic: crate::frame::IntrinsicBinding::Unresolved,
        class,
        method,
        parameters: vec![Value::Int(0)].into(),
        has_return_type: true,
    };
    let mut stack = JavaStack::new(64);
    assert!(stack.can_push_interpreted(&vm, &call));
    assert!(stack.can_push_interpreted(&vm, &call));
    call.intrinsic = crate::frame::IntrinsicBinding::Resolved(None);
    assert!(stack.can_push_interpreted(&vm, &call));
    let mut definition = call.method.definition().clone();
    definition.access_flags |= MethodAccessFlags::SYNCHRONIZED;
    call.method = Arc::new(Method::new_synthetic(
        definition,
        "recurse".to_owned(),
        "(I)I".to_owned(),
        call.method.parameters().clone(),
        call.method.return_type().cloned(),
    ));
    assert!(!stack.can_push_interpreted(&vm, &call));
    call.intrinsic = crate::frame::IntrinsicBinding::Unresolved;

    call.class = thread.class("java/lang/Object").await?;
    let original = call.class.try_get_method("hashCode", "()I")?;
    let mut definition = original.definition().clone();
    // Even a Java method with bytecode can have an intrinsic implementation.
    definition.access_flags.remove(MethodAccessFlags::NATIVE);
    call.method = Arc::new(Method::new_synthetic(
        definition,
        "hashCode".to_owned(),
        "()I".to_owned(),
        original.parameters().clone(),
        original.return_type().cloned(),
    ));
    assert!(!stack.can_push_interpreted(&vm, &call));
    assert!(!stack.can_push_interpreted(&vm, &call));
    call.intrinsic = crate::frame::IntrinsicBinding::Resolved(
        vm.method_registry()
            .method(call.class.name(), "hashCode", "()I")
            .copied()
            .map(crate::intrinsic_methods::BoundIntrinsic::Builtin),
    );
    assert!(!stack.can_push_interpreted(&vm, &call));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_can_push_interpreted_rejects_unverified_classes() -> Result<()> {
    for verify_mode in [VerifyMode::All, VerifyMode::Remote] {
        let gc_configuration = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
        let garbage_collector = GarbageCollector::with_config(gc_configuration);
        let configuration = ConfigurationBuilder::new()
            .interpreted(true)
            .verify_mode(verify_mode)
            .garbage_collector(garbage_collector)
            .build()?;
        let vm = VM::new(configuration).await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        assert!(
            !class.is_verified_ok(),
            "fresh test class must start unverified"
        );
        assert!(Thread::should_verify_class(&vm, &class));

        let call = MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Resolved(None),
            class: class.clone(),
            method,
            parameters: vec![Value::Int(0)].into(),
            has_return_type: true,
        };
        let mut stack = JavaStack::new(64);
        assert!(
            !stack.can_push_interpreted(&vm, &call),
            "unverified class must not bypass verification under {verify_mode:?}"
        );
        assert!(
            !stack.can_push_interpreted_in(&vm, &call, true),
            "unverified class must not bypass verification in continuations under {verify_mode:?}"
        );

        let _ = class.verify_cached_with(|| Ok(()));
        assert!(
            stack.can_push_interpreted(&vm, &call),
            "verified class should be eligible for sync interpreted push under {verify_mode:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_deep_interpreted_recursion_uses_java_stack() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    let (stack_pointer, stack_capacity) = {
        let stack = thread.stack.read();
        (stack.entries.as_ptr(), stack.entries.capacity())
    };

    let result = thread
        .try_execute(&class, &method, &[Value::Int(4_000)])
        .await?;

    assert_eq!(Value::Int(4_000), result);
    assert!(thread.frames()?.is_empty());
    {
        let stack = thread.stack.read();
        assert_eq!(0, stack.used_slots);
        assert_eq!(stack_pointer, stack.entries.as_ptr());
        assert_eq!(stack_capacity, stack.entries.capacity());
    }

    let result = thread
        .try_execute(&class, &method, &[Value::Int(4_000)])
        .await?;

    assert_eq!(Value::Int(4_000), result);
    let stack = thread.stack.read();
    assert_eq!(0, stack.used_slots);
    assert_eq!(stack_pointer, stack.entries.as_ptr());
    assert_eq!(stack_capacity, stack.entries.capacity());
    Ok(())
}

#[tokio::test]
async fn test_java_stack_overflow_is_catchable_and_cleans_up() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    thread.stack.write().max_slots = 64;
    let catch_method = class.try_get_method("catchOverflow", "()I")?;

    let result = thread
        .try_execute(&class, &catch_method, &[] as &[Value])
        .await?;

    assert_eq!(Value::Int(-1), result);
    assert!(thread.frames()?.is_empty());
    assert_eq!(0, thread.stack.read().used_slots);

    thread.stack.write().max_slots = DEFAULT_MAX_JAVA_STACK_SIZE / JAVA_STACK_SLOT_SIZE;
    let recurse = class.try_get_method("recurse", "(I)I")?;
    let result = thread
        .try_execute(&class, &recurse, &[Value::Int(10)])
        .await?;
    assert_eq!(Value::Int(10), result);
    Ok(())
}

#[tokio::test]
async fn test_implicit_exception_is_catchable_at_java_stack_limit() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("catchArithmetic", "()I")?;
    thread.stack.write().max_slots = Frame::stack_slots_for(&method)?;

    let result = thread.try_execute(&class, &method, &[] as &[Value]).await?;

    assert_eq!(Value::Int(42), result);
    assert!(thread.frames()?.is_empty());
    let stack = thread.stack.read();
    assert_eq!(0, stack.used_slots);
    assert_eq!(0, stack.overflow_reserve_depth);
    Ok(())
}

#[tokio::test]
async fn test_oversized_frame_is_rejected_with_stack_overflow() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("oversized", "()V")?;
    thread.stack.write().max_slots = 64;

    let result = thread.execute(&class, &method, &[] as &[Value]).await;

    assert!(matches!(
        result,
        Err(crate::Error::JavaError(StackOverflowError(_)))
    ));
    assert!(thread.frames()?.is_empty());
    assert_eq!(0, thread.stack.read().used_slots);
    Ok(())
}

#[tokio::test]
async fn test_frame_pool_preserves_snapshots_and_bounds_retained_storage() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    let other_method = class.try_get_method("catchArithmetic", "()I")?;
    let mut pool = JavaStack::new(8);
    let frame = pool.take_frame(&thread.thread, &class, &method);
    let pointer = Arc::as_ptr(&frame);
    let mut state = FrameState::default();
    state.reset(&class, &method, [Value::Int(99)])?;
    state.stack.push_int(17)?;
    let capacity = state.capacity();
    pool.recycle(frame, Some(state));
    assert_eq!(capacity, pool.pooled_slots);
    let mut state = pool.take_state();
    assert!(state.locals.is_empty());
    assert!(state.stack.is_empty());
    state.reset(&class, &method, [Value::Int(2)])?;
    assert_eq!(2, state.locals.get_int(0)?);
    assert_eq!(capacity, state.capacity());
    let frame = pool.take_frame(&thread.thread, &class, &other_method);
    assert_eq!(pointer, Arc::as_ptr(&frame));
    assert_eq!(0, frame.program_counter());
    let observer = frame.clone();
    pool.recycle(frame, Some(state));
    assert!(pool.free_frames.is_empty());
    let frame = pool.take_frame(&thread.thread, &class, &method);
    assert!(!Arc::ptr_eq(&observer, &frame));
    assert!(Arc::ptr_eq(observer.method(), &other_method));
    let weak = Arc::downgrade(&frame);
    pool.recycle(frame, None);
    assert!(pool.free_frames.is_empty());
    assert!(weak.upgrade().is_none());
    // A historical large method must not leave unbounded buffers in the pool.
    let oversized = FrameState {
        locals: crate::LocalVariables::with_max_size(2_048),
        ..FrameState::default()
    };
    pool.recycle(observer, Some(oversized));
    assert_eq!(capacity, pool.pooled_slots);
    assert!(pool.pooled_slots <= pool.max_slots + STACK_OVERFLOW_RESERVE_SLOTS);
    Ok(())
}

#[tokio::test]
async fn test_cancelled_execution_restores_leased_state_and_reuses_stack() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let class = recursive_test_class(&thread).await?;
    let method = class.try_get_method("recurse", "(I)I")?;
    {
        let parameters = [Value::Int(4_000)];
        let mut execution = std::pin::pin!(thread.execute(&class, &method, &parameters));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(execution.as_mut().poll(&mut context).is_pending());
        let stack = thread.stack.read();
        assert!(!stack.entries.is_empty());
        assert!(stack.entries.iter().any(|entry| entry.state.is_none()));
    }
    {
        let stack = thread.stack.read();
        assert!(stack.entries.is_empty());
        assert_eq!(0, stack.used_slots);
        assert!(!stack.free_states.is_empty());
        assert!(
            stack
                .free_states
                .iter()
                .all(|state| state.locals.is_empty() && state.stack.is_empty())
        );
    }
    assert_eq!(
        Some(Value::Int(10)),
        thread.execute(&class, &method, &[Value::Int(10)]).await?
    );
    Ok(())
}

#[tokio::test]
async fn test_execution_boundary_releases_frame_monitor() -> Result<()> {
    let (_vm, thread, class) = crate::test::class().await?;
    let method = class.try_get_method("test", "()V")?;
    let frame = Arc::new(Frame::new(&Arc::downgrade(&thread), &class, &method));
    assert_eq!(1, frame.stack_slots()?);

    let monitor = Arc::new(ristretto_types::monitor::Monitor::new());
    monitor.acquire(thread.id()).await?;
    {
        let _boundary = ExecutionBoundary {
            thread: &thread,
            depth: 0,
            monitor_checkpoint: thread.explicit_monitors.checkpoint(),
            completed: false,
        };
        thread.stack.write().push(
            frame,
            FrameState::default(),
            false,
            MonitorGuard::held(1, monitor.clone(), thread.id(), Value::Object(None)),
            None,
            None,
        )?;
    }

    assert!(thread.frames()?.is_empty());
    tokio::time::timeout(Duration::from_secs(1), monitor.acquire(thread.id() + 1))
        .await
        .map_err(|error| InternalError(error.to_string()))??;
    monitor.release(thread.id() + 1)?;
    Ok(())
}

#[tokio::test]
async fn test_sync_and_async_intrinsic_dispatch_releases_monitor() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let class = thread.class("java/lang/Object").await?;
    let object = Value::from_object(vm.garbage_collector(), Object::new(class.clone())?);
    let monitor_id = {
        let Value::Object(Some(reference)) = &object else {
            return Err(InternalError("missing object".into()));
        };
        get_monitor_id(reference)
            .ok_or_else(|| InternalError("object monitor ID missing".to_owned()))?
    };
    let monitor = vm.monitor_registry().monitor(monitor_id);

    for (name, descriptor, arguments, asynchronous, succeeds) in [
        ("hashCode", "()I", vec![object.clone()], false, true),
        // The receiver acquires the monitor; the invalid trailing operand fails inside
        // the synchronous intrinsic, exercising cleanup after an intrinsic error.
        (
            "hashCode",
            "()I",
            vec![object.clone(), Value::Int(1)],
            false,
            false,
        ),
        ("notify", "()V", vec![object.clone()], false, true),
        (
            "getClass",
            "()Ljava/lang/Class;",
            vec![object.clone()],
            true,
            true,
        ),
        (
            "wait0",
            "(J)V",
            vec![object.clone(), Value::Long(1)],
            true,
            true,
        ),
        (
            "wait0",
            "(J)V",
            vec![object.clone(), Value::Long(-1)],
            true,
            false,
        ),
    ] {
        let intrinsic = vm.method_registry().method(class.name(), name, descriptor);
        assert_eq!(
            matches!(
                intrinsic,
                Some(IntrinsicMethod::Async(_) | IntrinsicMethod::AsyncFast { .. })
            ),
            asynchronous
        );
        assert!(intrinsic.is_some());
        let original = class.try_get_method(name, descriptor)?;
        let mut definition = original.definition().clone();
        definition.access_flags |= MethodAccessFlags::SYNCHRONIZED;
        let method = Arc::new(Method::new_synthetic(
            definition,
            name.to_owned(),
            descriptor.to_owned(),
            original.parameters().clone(),
            original.return_type().cloned(),
        ));
        let result = thread.execute(&class, &method, &arguments).await;
        assert_eq!(succeeds, result.is_ok(), "{name}: {result:?}");
        if succeeds {
            assert_eq!(descriptor.ends_with('V'), result?.is_none());
        }
        assert!(!monitor.is_owned_by(thread.id()));
        // Repeat through a cached binding with arguments transferred from the caller stack.
        let mut caller = FrameState::default();
        caller.stack.reset(arguments.len());
        for value in &arguments {
            caller.stack.push(value.clone())?;
        }
        let call = MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Resolved(
                intrinsic
                    .copied()
                    .map(crate::intrinsic_methods::BoundIntrinsic::Builtin),
            ),
            class: class.clone(),
            method: method.clone(),
            parameters: CallParameters::Stack(arguments.len()),
            has_return_type: !descriptor.ends_with('V'),
        };
        let cached = thread.dispatch_method(call, Some(&mut caller)).await;
        assert_eq!(
            succeeds,
            cached.is_ok(),
            "cached {name}: {:?}",
            cached.as_ref().err()
        );
        assert!(caller.stack.is_empty());
        assert!(!monitor.is_owned_by(thread.id()));
        tokio::time::timeout(Duration::from_secs(1), monitor.acquire(thread.id() + 1))
            .await
            .map_err(|error| InternalError(error.to_string()))??;
        monitor.release(thread.id() + 1)?;
    }
    Ok(())
}

#[tokio::test]
async fn test_hello_world_class() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("HelloWorld").await?;
    assert_eq!("HelloWorld", class.name());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_vm_drop_only() -> Result<()> {
    let (vm, thread) = crate::test::thread().await.expect("thread");
    drop(thread);
    drop(vm);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_spawned_thread_keeps_vm_alive_through_termination() -> Result<()> {
    let (vm, _) = interpreted_test_thread().await?;
    let thread = vm.primordial_thread().await?;
    vm.wait_for_non_daemon_threads().await?;
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("DelayedThread")?;
    let super_class = constant_pool.add_class("java/lang/Thread")?;
    let constructor = constant_pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
    let sleep = constant_pool.add_method_ref(super_class, "sleep", "(J)V")?;
    let delay = constant_pool.add_long(100)?;
    let descriptor = constant_pool.add_utf8("()V")?;
    let code_name = constant_pool.add_utf8("Code")?;
    let mut methods = Vec::new();
    for (name, code) in [
        (
            CONSTRUCTOR_NAME,
            vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(constructor),
                Instruction::Return,
            ],
        ),
        (
            "run",
            vec![
                Instruction::Ldc2_w(delay),
                Instruction::Invokestatic(sleep),
                Instruction::Return,
            ],
        ),
    ] {
        methods.push(ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: constant_pool.add_utf8(name)?,
            descriptor_index: descriptor,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        });
    }
    let class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            methods,
            ..Default::default()
        },
    )?;
    thread.register_class(class).await?;
    let object = thread
        .object("DelayedThread", "", &[] as &[Value])
        .await
        .map_err(|error| InternalError(format!("construct delayed thread: {error}")))?;
    thread
        .invoke(
            "java/lang/Thread",
            "start0()V",
            std::slice::from_ref(&object),
        )
        .await
        .map_err(|error| InternalError(format!("start delayed thread: {error}")))?;
    let id = u64::try_from(object.as_object_ref()?.value("eetop")?.as_i64()?)?;
    let handle = vm
        .thread_handles()
        .get_mut(&id)
        .await
        .and_then(|mut handle| handle.join_handle.take())
        .ok_or_else(|| InternalError("Missing spawned thread handle".to_string()))?;
    let weak_vm = Arc::downgrade(&vm);
    drop(thread);
    drop(vm);
    // The last external VM owner is gone before run() finishes. Its task must
    // retain the heap through status updates and join notifications, then release it.
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|error| InternalError(error.to_string()))?
        .map_err(|error| InternalError(error.to_string()))?;
    assert!(weak_vm.upgrade().is_none());
    Ok(())
}

#[tokio::test]
async fn test_primitive_class() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let class = thread.class("int").await?;
    assert_eq!("int", class.name());
    Ok(())
}

#[tokio::test]
async fn test_class_inheritance() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let hash_map = thread.class("java/util/HashMap").await?;
    assert_eq!("java/util/HashMap", hash_map.name());

    let abstract_map = hash_map.parent()?.expect("HashMap parent");
    assert_eq!("java/util/AbstractMap", abstract_map.name());

    let object = abstract_map.parent()?.expect("AbstractMap parent");
    assert_eq!("java/lang/Object", object.name());
    assert!(object.parent()?.is_none());
    Ok(())
}

#[tokio::test]
async fn test_loaded_class_assignability() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object = thread.class("java.lang.Object").await?;
    let string = thread.class("java.lang.String").await?;
    let serializable = thread.class("java.io.Serializable").await?;
    let int_array = thread.class("[I").await?;
    let object_array = thread.class("[Ljava/lang/Object;").await?;
    let string_array = thread.class("[Ljava/lang/String;").await?;
    let object_matrix = thread.class("[[Ljava/lang/Object;").await?;

    for (target, source, expected) in [
        (&object, &object, true),
        (&object, &string, true),
        (&string, &object, false),
        (&string, &serializable, false),
        (&object, &serializable, true),
        (&object_array, &object, false),
        (&object, &int_array, true),
        (&int_array, &int_array, true),
        (&object, &object_array, true),
        (&object_array, &object_array, true),
        (&object_array, &int_array, false),
        (&int_array, &object_array, false),
        (&object_array, &string_array, true),
        (&string_array, &object_array, false),
        (&object_array, &object_matrix, true),
        (&object_matrix, &object_array, false),
    ] {
        assert_eq!(
            target.is_assignable_from(thread.as_ref(), source).await?,
            expected,
            "{}.isAssignableFrom({})",
            target.name(),
            source.name()
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_new_object_integer() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let object = thread.object("java/lang/Integer", "I", &[42]).await?;
    let value = object.as_i32()?;
    assert_eq!(42, value);
    Ok(())
}

#[tokio::test]
async fn test_print_stack_trace() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    thread.print_stack_trace().await;
    Ok(())
}

#[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
#[test]
fn test_execute_grows_native_stack_on_small_thread() -> Result<()> {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| InternalError(error.to_string()))?;
            let (_vm, thread, class, method) = runtime.block_on(async {
                let (vm, thread) = interpreted_test_thread().await?;
                let class = thread.class("java.lang.Integer").await?;
                let method = class.try_get_method("valueOf", "(I)Ljava/lang/Integer;")?;
                Ok::<_, crate::Error>((vm, thread, class, method))
            })?;
            // Run on a 384 KiB segment (below `NATIVE_STACK_RED_ZONE`); `InterpreterFuture`
            // must grow a fresh segment instead of throwing a spurious `StackOverflowError`.
            stacker::grow(384 * 1024, || {
                let result =
                    runtime.block_on(thread.try_execute(&class, &method, &[Value::Int(42)]))?;
                assert_eq!(42, result.as_i32()?);
                Ok(())
            })
        })
        .map_err(|error| InternalError(error.to_string()))?
        .join()
        .map_err(|_| InternalError("small-stack test thread panicked".to_string()))?
}

#[tokio::test]
async fn test_throwable_error_formatting_after_vm_drop() -> Result<()> {
    let error = {
        let configuration = ConfigurationBuilder::new().interpreted(true).build()?;
        let vm = VM::new(configuration).await?;
        let result = vm
            .invoke(
                "java.lang.Integer",
                "parseInt(Ljava/lang/String;)I",
                &["not-a-number"],
            )
            .await;
        drop(vm);
        match result {
            Err(error @ crate::Error::Throwable(_)) => error,
            other => {
                return Err(InternalError(format!(
                    "expected Throwable error, got {other:?}"
                )));
            }
        }
    };
    let display = format!("{error}");
    let debug = format!("{error:?}");
    assert!(
        display.contains("Throwable"),
        "unexpected display: {display}"
    );
    assert!(debug.contains("Throwable"), "unexpected debug: {debug}");
    Ok(())
}

#[tokio::test]
async fn test_sleep_ignores_unpark_but_wakes_on_interrupt() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;

    // Unparking a sleeping thread must NOT wake `Thread::sleep` prematurely.
    let sleeper = thread.clone();
    let start = std::time::Instant::now();
    let sleep_task = tokio::spawn(async move { sleeper.sleep(Duration::from_millis(160)).await });
    tokio::time::sleep(Duration::from_millis(25)).await;
    thread.unpark();
    thread.unpark();
    let interrupted = sleep_task
        .await
        .map_err(|error| InternalError(error.to_string()))?;
    let elapsed = start.elapsed();
    assert!(!interrupted, "unpark must not report interruption");
    assert!(
        elapsed >= Duration::from_millis(130),
        "LockSupport.unpark woke Thread.sleep prematurely after {elapsed:?}"
    );

    // The permit granted by `unpark` above should still allow an immediate `park()` return.
    let park_start = std::time::Instant::now();
    thread.park(false, 5_000_000_000).await?;
    assert!(park_start.elapsed() < Duration::from_millis(500));

    // Interrupting a sleeping thread MUST wake it promptly and clear the interrupt flag.
    let sleeper = thread.clone();
    let interrupt_start = std::time::Instant::now();
    let sleep_task = tokio::spawn(async move { sleeper.sleep(Duration::from_secs(5)).await });
    tokio::time::sleep(Duration::from_millis(25)).await;
    thread.interrupt();
    let interrupted = sleep_task
        .await
        .map_err(|error| InternalError(error.to_string()))?;
    assert!(interrupted, "interrupt must return true from sleep");
    assert!(
        interrupt_start.elapsed() < Duration::from_secs(1),
        "interrupt did not wake Thread.sleep promptly"
    );
    assert!(
        !thread.is_interrupted(false),
        "interrupted sleep must clear interrupt flag"
    );
    Ok(())
}

#[tokio::test]
async fn test_frame_rewind_one_instruction_preserves_valid_boundary() -> Result<()> {
    let (_vm, thread) = interpreted_test_thread().await?;
    let object_class = thread.class("java/lang/Object").await?;
    // Pick a method containing a multi-byte `invokevirtual` instruction (e.g. `Object.wait(long)`).
    let method = object_class.try_get_method("wait", "(J)V")?;
    let invoke_idx = method
        .code()
        .iter()
        .position(|ins| matches!(ins, Instruction::Invokevirtual(_)))
        .expect("Object.wait(long) contains invokevirtual");
    let invoke_bci = method
        .instruction_offset(invoke_idx)
        .expect("valid invokevirtual BCI");
    let next_bci = method
        .instruction_offset(invoke_idx + 1)
        .expect("valid post-call BCI");
    assert!(
        next_bci - invoke_bci >= 3,
        "invokevirtual is a 3-byte instruction"
    );

    let frame = Frame::new(&Arc::downgrade(&thread), &object_class, &method);
    frame.set_instruction_index(invoke_idx + 1);
    assert_eq!(frame.program_counter(), next_bci);

    frame.rewind_one_instruction();
    assert_eq!(frame.instruction_index_raw(), invoke_idx);
    assert_eq!(frame.program_counter(), invoke_bci);
    assert_ne!(frame.instruction_index_raw(), usize::MAX);

    // Direct restore via `set_instruction_index` also preserves exact valid boundary.
    frame.set_instruction_index(invoke_idx + 1);
    frame.set_instruction_index(invoke_idx);
    assert_eq!(frame.instruction_index_raw(), invoke_idx);
    assert_eq!(frame.program_counter(), invoke_bci);
    Ok(())
}

#[tokio::test]
async fn test_verifier_rejects_missing_unassignable_class() -> Result<()> {
    let configuration = ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(VerifyMode::All)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 3);

    // Build a Java 8 (v52) class whose method `String bad(MissingSub x) { return x; }`
    // requires verifying `is_assignable("java/lang/String", "example/MissingSub")`.
    // When `example/MissingSub` fails to load, verification MUST fail rather than optimistically
    // returning `Ok(true)`.
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class("MissingSourceVerifyTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let code_name = cp.add_utf8("Code")?;
    let method_name = cp.add_utf8("bad")?;
    let method_desc = cp.add_utf8("(Lexample/MissingSub;)Ljava/lang/String;")?;
    let class_file = ClassFile {
        version: ristretto_classfile::JAVA_8,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: method_name,
            descriptor_index: method_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Aload_0, Instruction::Areturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }],
        ..Default::default()
    };
    let class = Class::from(None, class_file)?;
    class.set_parent(Some(thread.class("java/lang/Object").await?))?;
    let result = thread.verify_class_if_needed(&vm, &class).await;
    assert!(
        matches!(
            result,
            Err(crate::Error::JavaError(
                crate::JavaError::NoClassDefFoundError(_)
            ))
        ),
        "expected NoClassDefFoundError when missing source class cannot be loaded, got {result:?}"
    );

    // Also verify missing TARGET class (`MissingTarget bad(String x) { return x; }`) is rejected!
    let mut cp2 = ConstantPool::new();
    let this_class2 = cp2.add_class("MissingTargetVerifyTest")?;
    let super_class2 = cp2.add_class("java/lang/Object")?;
    let code_name2 = cp2.add_utf8("Code")?;
    let method_name2 = cp2.add_utf8("bad")?;
    let method_desc2 = cp2.add_utf8("(Ljava/lang/String;)Lexample/MissingTarget;")?;
    let class_file2 = ClassFile {
        version: ristretto_classfile::JAVA_8,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp2,
        this_class: this_class2,
        super_class: super_class2,
        methods: vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: method_name2,
            descriptor_index: method_desc2,
            attributes: vec![Attribute::Code {
                name_index: code_name2,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Aload_0, Instruction::Areturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }],
        ..Default::default()
    };
    let class2 = Class::from(None, class_file2)?;
    class2.set_parent(Some(thread.class("java/lang/Object").await?))?;
    let result2 = thread.verify_class_if_needed(&vm, &class2).await;
    assert!(
        matches!(
            result2,
            Err(crate::Error::JavaError(
                crate::JavaError::NoClassDefFoundError(_)
            ))
        ),
        "expected NoClassDefFoundError when missing target class cannot be loaded, got {result2:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_passive_class_loading_defers_verification_until_use() -> Result<()> {
    use crate::JavaObject;

    let configuration = ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(VerifyMode::All)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 4);

    // Optional helper class whose bytecode references missing optional dependencies
    // (analogous to Spring's `TransactionAspectSupport$ReactiveTransactionSupport`).
    let mut opt_cp = ConstantPool::new();
    let opt_this = opt_cp.add_class("OptionalReactiveSupport")?;
    let opt_super = opt_cp.add_class("java/lang/Object")?;
    let opt_code = opt_cp.add_utf8("Code")?;
    let opt_name = opt_cp.add_utf8("adapt")?;
    let opt_desc = opt_cp.add_utf8("(Lexample/MissingFlux;)Lexample/MissingPublisher;")?;
    let opt_class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_8,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: opt_cp,
            this_class: opt_this,
            super_class: opt_super,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: opt_name,
                descriptor_index: opt_desc,
                attributes: vec![Attribute::Code {
                    name_index: opt_code,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Aload_0, Instruction::Areturn],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(opt_class.clone()).await?;

    // Outer holder class with a method returning `OptionalReactiveSupport`.
    let mut holder_cp = ConstantPool::new();
    let holder_this = holder_cp.add_class("HolderWithOptionalReturn")?;
    let holder_super = holder_cp.add_class("java/lang/Object")?;
    let holder_code = holder_cp.add_utf8("Code")?;
    let holder_name = holder_cp.add_utf8("getSupport")?;
    let holder_desc = holder_cp.add_utf8("()LOptionalReactiveSupport;")?;
    let holder_class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_8,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: holder_cp,
            this_class: holder_this,
            super_class: holder_super,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: holder_name,
                descriptor_index: holder_desc,
                attributes: vec![Attribute::Code {
                    name_index: holder_code,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Aconst_null, Instruction::Areturn],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(holder_class.clone()).await?;

    // Inspecting `HolderWithOptionalReturn.class.getDeclaredMethods()` passively loads
    // `OptionalReactiveSupport` as a return type and MUST NOT eagerly verify its bytecode.
    let holder_mirror = holder_class.to_object(&thread).await?;
    let methods = thread
        .try_invoke(
            "java/lang/Class",
            "getDeclaredMethods()[Ljava/lang/reflect/Method;",
            &[holder_mirror],
        )
        .await?;
    assert!(!methods.is_null());
    assert!(
        !opt_class.is_verified(),
        "passive signature loading via getDeclaredMethods() must not eagerly verify referenced types"
    );

    // Explicitly initializing `OptionalReactiveSupport` MUST verify it and report
    // NoClassDefFoundError for the missing target type per JVMS §4.10.1.2.
    let init_res = thread.initialize_class(&opt_class).await;
    assert!(
        matches!(
            init_res,
            Err(crate::Error::JavaError(
                crate::JavaError::NoClassDefFoundError(_)
            ))
        ),
        "expected NoClassDefFoundError when initializing OptionalReactiveSupport, got {init_res:?}"
    );
    Ok(())
}

#[test]
fn test_instruction_budget_remaining_and_consume() {
    let thread = Thread::new(&Weak::new(), 1);
    {
        let mut budget = thread.instruction_budget();
        let initial = budget.remaining();
        assert!(initial > 0);
        budget.consume(5);
        assert_eq!(budget.remaining(), initial.saturating_sub(5));
    }
    assert_eq!(thread.instruction_count(), 5);
}

fn synthetic_static_class(name: &str, max_locals: u16) -> Result<Arc<Class>> {
    let mut cp = ConstantPool::default();
    let super_class = cp.add_class("java/lang/Object")?;
    let this_class = cp.add_class(name)?;
    let code_index = cp.add_utf8("Code")?;
    let method_name = cp.add_utf8("step")?;
    let method_desc = cp.add_utf8("(I)I")?;
    let void_name = cp.add_utf8("noop")?;
    let void_desc = cp.add_utf8("()V")?;
    let step_ref = cp.add_method_ref(this_class, "step", "(I)I")?;
    let step_method = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: method_name,
        descriptor_index: method_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals,
            code: vec![
                Instruction::Iload_0,
                Instruction::Invokestatic(step_ref),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let void_method = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: void_name,
        descriptor_index: void_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 1,
            max_locals: 0,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    Ok(Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![step_method, void_method],
            ..Default::default()
        },
    )?)
}

#[tokio::test]
async fn test_class_ref_table_and_frame_cache_paths() -> Result<()> {
    let (vm, thread) = interpreted_test_thread().await?;
    let gc = vm.garbage_collector();

    assert!(!thread.has_pending_safepoint_or_control());
    thread.thread_control.pending.store(true, Ordering::Relaxed);
    assert!(thread.has_pending_safepoint_or_control());
    thread
        .thread_control
        .pending
        .store(false, Ordering::Relaxed);

    let mut classes = Vec::new();
    for idx in 0..140 {
        let cls = synthetic_static_class(&format!("InlinePerfClass{idx}"), 1)?;
        thread.register_class(cls.clone()).await?;
        classes.push(cls);
    }

    let primary_class = classes.first().expect("primary class");
    let primary_method = primary_class.try_get_method("step", "(I)I")?;
    let void_method = primary_class.try_get_method("noop", "()V")?;
    let bad_locals_class = synthetic_static_class("InlinePerfBadLocals", 0)?;
    let bad_locals_method = bad_locals_class.try_get_method("step", "(I)I")?;

    let mut stack = JavaStack::new(64);
    stack.sync_class_refs_epoch(1);
    assert!(stack.ensure_top_class_refs(&vm).is_err());
    assert!(stack.top_entry_and_refs_mut(0).is_err());
    assert!(stack.complete_inline_return(gc, 0, None).is_err());

    let root_frame = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        primary_class,
        &primary_method,
    ));
    assert_ne!(root_frame.class_file_ptr(), 0);
    assert_eq!(root_frame.invalid_program_counter_raw(), 0);
    let mut root_state = FrameState::default();
    root_state.reset(primary_class, &primary_method, [Value::Int(7)])?;
    stack.push(
        root_frame,
        root_state,
        true,
        MonitorGuard::default(),
        None,
        None,
    )?;
    assert!(stack.ensure_top_class_refs(&vm)?.is_none());
    assert!(stack.top_entry_and_refs_mut(0).is_err());

    {
        let top_state = stack.entries.last_mut().unwrap().state.as_mut().unwrap();
        let _ = top_state.unpin_for_sync(gc);
    }
    let refs_slot = stack.ensure_top_class_refs(&vm)?.expect("refs slot");
    assert_eq!(stack.ensure_top_class_refs(&vm)?, Some(refs_slot));
    assert!(stack.top_entry_and_refs_mut(refs_slot).is_ok());

    for cls in &classes {
        let m = cls.try_get_method("step", "(I)I")?;
        let slot = stack.class_refs.ensure(&vm, cls, &m);
        let slot_again = stack.class_refs.ensure(&vm, cls, &m);
        assert_eq!(slot, slot_again);
    }
    stack.sync_class_refs_epoch(2);
    assert!(stack.ensure_top_class_refs(&vm)?.is_some());

    // 2-way cached_frames recycling, same-method reuse, eviction to free_frames, and drain.
    let f1 = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        primary_class,
        &primary_method,
    ));
    let f2 = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        primary_class,
        &primary_method,
    ));
    let f3 = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        primary_class,
        &primary_method,
    ));
    stack.recycle(f1, None);
    stack.recycle(f2, None);
    stack.recycle(f3, None);
    let _hit0 = stack.take_frame(&Arc::downgrade(&thread), primary_class, &primary_method);
    let _hit1 = stack.take_frame(&Arc::downgrade(&thread), primary_class, &primary_method);
    let _from_free = stack.take_frame(&Arc::downgrade(&thread), primary_class, &void_method);
    let f4 = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        &bad_locals_class,
        &bad_locals_method,
    ));
    stack.recycle(f4, None);
    let _drained = stack.take_frame(&Arc::downgrade(&thread), primary_class, &void_method);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Exercises inline call fast paths and frame reuse end to end"
)]
async fn test_java_stack_inline_call_paths() -> Result<()> {
    let (vm, thread) = interpreted_test_thread().await?;
    let gc = vm.garbage_collector();
    let primary_class = synthetic_static_class("InlineCallTargetClass", 1)?;
    thread.register_class(primary_class.clone()).await?;
    let primary_method = primary_class.try_get_method("step", "(I)I")?;
    let cp_idx = primary_class
        .constant_pool()
        .iter()
        .enumerate()
        .find_map(|(i, c)| {
            matches!(c, ristretto_classfile::Constant::MethodRef { .. })
                .then_some(u16::try_from(i + 1).ok())
                .flatten()
        })
        .expect("method ref cp_idx");

    let mut stack = JavaStack::new(64);
    let root_frame = Arc::new(Frame::new(
        &Arc::downgrade(&thread),
        &primary_class,
        &primary_method,
    ));
    let mut root_state = FrameState::default();
    root_state.reset(&primary_class, &primary_method, [Value::Int(7)])?;
    let _ = root_state.unpin_for_sync(gc);
    stack.push(
        root_frame.clone(),
        root_state,
        true,
        MonitorGuard::default(),
        None,
        None,
    )?;
    let refs_slot = stack.ensure_top_class_refs(&vm)?.expect("refs slot");

    let kind = crate::method_ref_cache::InvokeKind::Static;
    let target = crate::frame::fast_dispatch::InlineTargetKind::Static;

    // Missing refs slot and unresolved inline target errors.
    assert!(
        stack
            .push_inline_call(&thread, &vm, gc, 999, cp_idx, kind, target, 1, true, false)
            .is_err()
    );
    assert!(
        stack
            .push_inline_call(
                &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, true, false
            )
            .is_err()
    );

    // Resolve and cache the method reference so inline lookup succeeds.
    let _ = crate::instruction::resolve_method_ref(&root_frame, cp_idx, kind).await?;

    // OperandStackUnderflow when caller stack has 0 values but arg_count = 1.
    assert!(matches!(
        stack.push_inline_call(
            &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, true, false
        ),
        Err(crate::Error::OperandStackUnderflow)
    ));

    // StackOverflowError (reserve == 0) and emergency reserve exhausted (reserve > 0).
    let saved_max = stack.max_slots;
    stack.max_slots = stack.used_slots;
    assert!(matches!(
        stack.push_inline_call(
            &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, true, false
        ),
        Err(crate::Error::JavaError(StackOverflowError(_)))
    ));
    stack.overflow_reserve_depth = 1;
    stack.max_slots = 0;
    stack.used_slots = STACK_OVERFLOW_RESERVE_SLOTS + 1;
    assert!(matches!(
        stack.push_inline_call(
            &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, true, false
        ),
        Err(InternalError(_))
    ));
    stack.overflow_reserve_depth = 0;
    stack.max_slots = saved_max;
    stack.used_slots = 4;

    // Successful inline call push + ResumedCaller (value & void) + CompletedRoot.
    stack
        .entries
        .last_mut()
        .unwrap()
        .state
        .as_mut()
        .unwrap()
        .stack
        .push_frame_value(crate::local_variables::FrameValue::Int(42))?;
    assert!(
        stack
            .push_inline_call(
                &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, true, false
            )?
            .is_none()
    );
    assert!(matches!(
        stack.complete_inline_return(gc, 0, Some(crate::local_variables::FrameValue::Int(42)))?,
        super::InlineReturnOutcome::ResumedCaller
    ));

    assert!(
        stack
            .push_inline_call(
                &thread, &vm, gc, refs_slot, cp_idx, kind, target, 1, false, false
            )?
            .is_none()
    );
    assert!(matches!(
        stack.complete_inline_return(gc, 0, None)?,
        super::InlineReturnOutcome::ResumedCaller
    ));
    assert!(matches!(
        stack.complete_inline_return(gc, 0, Some(crate::local_variables::FrameValue::Int(7)))?,
        super::InlineReturnOutcome::CompletedRoot(Some(Value::Int(7)))
    ));
    Ok(())
}

#[tokio::test]
async fn test_explicit_monitors_raw_fast_paths_and_edge_cases() -> Result<()> {
    let (vm, thread_a) = interpreted_test_thread().await?;
    let thread_b = Thread::new(&Arc::downgrade(&vm), 2);
    let gc = vm.garbage_collector();

    let obj_class = thread_a.class("java/lang/Object").await?;
    let first_obj =
        Value::try_from_object_async(gc, Object::new_in_async(gc, obj_class.clone()).await?)
            .await?;
    let second_obj =
        Value::try_from_object_async(gc, Object::new_in_async(gc, obj_class).await?).await?;
    let Value::Object(Some(first_gc)) = &first_obj else {
        panic!("expected object");
    };
    let Value::Object(Some(second_gc)) = &second_obj else {
        panic!("expected object");
    };
    let first_href = first_gc.heap_ref();
    let second_href = second_gc.heap_ref();

    // Unheld exit falls back to registry and raises IllegalMonitorStateException.
    assert!(thread_a.exit_monitor_raw(&vm, gc, first_href).is_err());

    // Enter first twice (cache miss then last_monitor cache hit) and enter second.
    assert!(thread_a.try_enter_monitor_raw(&vm, gc, first_href)?);
    assert!(thread_a.try_enter_monitor_raw(&vm, gc, first_href)?);
    assert!(thread_a.try_enter_monitor_raw(&vm, gc, second_href)?);

    // Contended try_enter_monitor_raw from second thread returns Ok(false).
    assert!(!thread_b.try_enter_monitor_raw(&vm, gc, first_href)?);

    // visit_roots & snapshot_held see unpinned held monitor objects.
    let mut visited = 0usize;
    thread_a
        .explicit_monitors
        .visit_roots(&mut |_| visited += 1);
    assert!(visited >= 3);
    let snap = thread_a.explicit_monitors.snapshot_held(Some(gc));
    assert_eq!(snap.len(), 3);

    // detach_since pins unpinned held monitors in place; reattach restores them.
    let detached = thread_a.explicit_monitors.detach_since(0, gc);
    assert_eq!(detached.len(), 3);
    thread_a.explicit_monitors.reattach(detached);

    // Non-LIFO exit (exit first while second is on top) + LIFO exits.
    thread_a.exit_monitor_raw(&vm, gc, first_href)?;
    thread_a.exit_monitor_raw(&vm, gc, second_href)?;
    thread_a.exit_monitor_raw(&vm, gc, first_href)?;
    assert_eq!(thread_a.explicit_monitors.snapshot_held(Some(gc)).len(), 0);
    Ok(())
}

fn build_single_static_method_class(
    class_name: &str,
    descriptor: &str,
    code: Vec<Instruction>,
    build_code_attrs: impl FnOnce(&mut ConstantPool<'_>) -> Result<Vec<Attribute>>,
) -> Result<Arc<Class>> {
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class(class_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let code_name = cp.add_utf8("Code")?;
    let method_name = cp.add_utf8("f")?;
    let method_desc = cp.add_utf8(descriptor)?;
    let attributes = build_code_attrs(&mut cp)?;
    Ok(Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_8,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: method_name,
                descriptor_index: method_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code,
                    exception_table: Vec::new(),
                    attributes,
                }],
            }],
            ..Default::default()
        },
    )?)
}

#[tokio::test]
async fn test_verifier_preserves_exact_error_classes() -> Result<()> {
    use ristretto_classfile::attributes::{StackFrame, VerificationType};

    let configuration = ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(VerifyMode::All)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 5);
    let object_class = thread.class("java/lang/Object").await?;

    // 1. Malformed StackMapTable CP entry -> ClassFormatError (not VerifyError).
    let cf_class = build_single_static_method_class(
        "BadSmtCpClass",
        "()V",
        vec![Instruction::Goto(3), Instruction::Return],
        |cp| {
            let smt = cp.add_utf8("StackMapTable")?;
            let bad_utf8 = cp.add_utf8("NotAClassEntry")?;
            Ok(vec![Attribute::StackMapTable {
                name_index: smt,
                frames: vec![StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: 3,
                    locals: vec![VerificationType::Object {
                        cpool_index: bad_utf8,
                    }],
                    stack: Vec::new(),
                }],
            }])
        },
    )?;
    cf_class.set_parent(Some(object_class.clone()))?;
    let cf_res = thread.verify_class_if_needed(&vm, &cf_class).await;
    assert!(
        matches!(
            cf_res,
            Err(crate::Error::JavaError(crate::JavaError::ClassFormatError(
                _
            )))
        ),
        "expected ClassFormatError for malformed StackMapTable CP entry, got {cf_res:?}"
    );

    // 2. Actual bytecode type mismatch -> VerifyError.
    let ve_class = build_single_static_method_class(
        "TypeMismatchClass",
        "(Ljava/lang/Integer;)Ljava/lang/String;",
        vec![Instruction::Aload_0, Instruction::Areturn],
        |_| Ok(Vec::new()),
    )?;
    ve_class.set_parent(Some(object_class.clone()))?;
    let ve_res = thread.verify_class_if_needed(&vm, &ve_class).await;
    assert!(
        matches!(
            ve_res,
            Err(crate::Error::JavaError(crate::JavaError::VerifyError(_)))
        ),
        "expected VerifyError for type mismatch, got {ve_res:?}"
    );

    // 3. Interface assignability target does NOT load missing source class (JVMS §4.10.1.2).
    let iface_class = build_single_static_method_class(
        "IfaceTargetMissingSrc",
        "(Lexample/DoesNotExist;)Ljava/lang/Runnable;",
        vec![Instruction::Aload_0, Instruction::Areturn],
        |_| Ok(Vec::new()),
    )?;
    iface_class.set_parent(Some(object_class))?;
    thread.verify_class_if_needed(&vm, &iface_class).await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn sleep_and_past_park_and_hrtimer_compaction_complete_cleanly() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    // 1. Short sleep via `native_hrtimer` completes cleanly without hanging.
    let interrupted = tokio::time::timeout(
        Duration::from_secs(5),
        thread.sleep(Duration::from_millis(5)),
    )
    .await
    .expect("sleep must complete promptly");
    assert!(!interrupted);

    // 2. Absolute `park` in the past (`duration == Duration::ZERO`) returns immediately.
    tokio::time::timeout(Duration::from_secs(5), thread.park(true, 1))
        .await
        .expect("past absolute park must return immediately")?;

    // 3. Burst of canceled long-deadline timers triggers heap compaction without unbounded growth.
    let far = std::time::Instant::now() + Duration::from_secs(30);
    let mut guards = Vec::with_capacity(400);
    for _ in 0..400 {
        guards.push(super::native_hrtimer::schedule(far));
    }
    assert_eq!(guards.len(), 400);
    guards.clear();
    // Scheduling one more timer after dropping all 400 triggers tombstone pruning cleanly.
    let next =
        super::native_hrtimer::schedule(std::time::Instant::now() + Duration::from_millis(2));
    drop(next);
    Ok(())
}
