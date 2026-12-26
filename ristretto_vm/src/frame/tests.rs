use super::{
    BatchExit, CallParameters, ExecutionResult, Frame, FrameState, INSTRUCTION_BATCH_SIZE,
    IntrinsicBinding, MethodCall,
};
use crate::Error::{InternalError, InvalidProgramCounter};
use crate::configuration::ConfigurationBuilder;
use crate::thread::Thread;
use crate::{LocalVariables, Result, VM};
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
use ristretto_classloader::{Class, ClassPath, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::task::{Context, Waker};

fn batch_test_frame(
    code: impl FnOnce(u16) -> Vec<Instruction>,
) -> Result<(Arc<Thread>, Frame, FrameState)> {
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("BatchTest")?;
    let name_index = constant_pool.add_utf8("test")?;
    let descriptor_index = constant_pool.add_utf8("(I)I")?;
    let code_index = constant_pool.add_utf8("Code")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool,
            this_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack: 2,
                    max_locals: 1,
                    code: code(this_class),
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let thread = Thread::new(&Weak::new(), 1);
    let method = class.try_get_method("test", "(I)I")?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let mut state = FrameState::default();
    state.reset(&class, &method, [Value::Int(1_000)])?;
    Ok((thread, frame, state))
}

#[test]
fn test_synchronous_batch_commits_budget_on_fault_and_invalid_pc() -> Result<()> {
    for debug in [false, true] {
        let (thread, frame, mut state) =
            batch_test_frame(|_| vec![Instruction::Iconst_1, Instruction::Pop, Instruction::Pop])?;
        let mut remaining = INSTRUCTION_BATCH_SIZE;
        assert!(matches!(
            frame.execute_sync_batch(&thread, &mut state, &mut remaining, debug)?,
            BatchExit::Fault(crate::Error::OperandStackUnderflow)
        ));
        assert_eq!(3, thread.instruction_count());
        assert_eq!(2, frame.program_counter());
        assert_eq!(253, remaining);

        let (thread, frame, mut state) = batch_test_frame(|_| vec![Instruction::Nop])?;
        let mut remaining = INSTRUCTION_BATCH_SIZE;
        assert!(matches!(
            frame.execute_sync_batch(&thread, &mut state, &mut remaining, debug),
            Err(InvalidProgramCounter(1))
        ));
        assert_eq!(1, thread.instruction_count());
        assert_eq!(1, frame.program_counter());
        assert_eq!(255, remaining);
    }
    Ok(())
}

#[test]
fn test_branch_faults_publish_the_opcode_byte_offset() -> Result<()> {
    for (branch, target) in [
        (Instruction::Ifeq(0), None),
        (Instruction::Goto(-2), Some(1)),
        (Instruction::Goto(3), Some(6)),
    ] {
        let (thread, frame, mut state) =
            batch_test_frame(|_| vec![Instruction::Bipush(42), Instruction::Pop, branch])?;
        let mut remaining = INSTRUCTION_BATCH_SIZE;
        let boundary = frame.execute_sync_batch(&thread, &mut state, &mut remaining, false)?;
        match target {
            None => assert!(matches!(
                boundary,
                BatchExit::Fault(crate::Error::OperandStackUnderflow)
            )),
            Some(target) => assert!(
                matches!(boundary, BatchExit::Fault(InvalidProgramCounter(pc)) if pc == target)
            ),
        }
        assert_eq!(3, frame.program_counter());
        assert_eq!(3, thread.instruction_count());
        assert_eq!(INSTRUCTION_BATCH_SIZE - 3, remaining);
    }
    Ok(())
}

#[test]
fn test_legacy_subroutines_return_to_the_next_bytecode() -> Result<()> {
    for branch in [Instruction::Jsr(-3), Instruction::Jsr_w(-3)] {
        let (thread, frame, mut state) = batch_test_frame(|_| {
            vec![
                Instruction::Goto(6),
                Instruction::Astore_0,
                Instruction::Ret(0),
                branch,
                Instruction::Bipush(42),
                Instruction::Ireturn,
            ]
        })?;
        let mut remaining = INSTRUCTION_BATCH_SIZE;
        assert!(matches!(
            frame.execute_sync_batch(&thread, &mut state, &mut remaining, false)?,
            BatchExit::Complete(ExecutionResult::Return(Some(Value::Int(42))))
        ));
    }
    Ok(())
}

#[test]
fn test_program_counter_exposes_bytes_and_rejects_operand_bytes() -> Result<()> {
    let (thread, frame, mut state) = batch_test_frame(|_| {
        vec![
            Instruction::Bipush(42),
            Instruction::Pop,
            Instruction::Return,
        ]
    })?;
    frame.set_program_counter(2);
    assert_eq!(2, frame.program_counter());
    assert_eq!(2, ristretto_types::Frame::program_counter(&frame));

    frame.set_program_counter(1);
    assert_eq!(1, frame.program_counter());
    let mut remaining = INSTRUCTION_BATCH_SIZE;
    assert!(matches!(
        frame.execute_sync_batch(&thread, &mut state, &mut remaining, false),
        Err(InvalidProgramCounter(1))
    ));
    Ok(())
}

#[test]
fn test_stack_arguments_fill_reused_wide_locals() -> Result<()> {
    let (_thread, frame, _) = batch_test_frame(|_| vec![Instruction::Return])?;
    let mut definition = frame.class().class_file().clone();
    let definition_method = definition.methods.first_mut().expect("test method");
    definition_method.descriptor_index = definition.constant_pool.add_utf8("(JD)D")?;
    for attribute in &mut definition_method.attributes {
        if let Attribute::Code { max_locals, .. } = attribute {
            *max_locals = 6;
        }
    }
    let class = Class::from(None, definition)?;
    let method = class.try_get_method("test", "(JD)D")?;
    let mut caller = FrameState::default();
    caller.stack.reset(3);
    caller.stack.push_int(19)?;
    caller.stack.push_long(42)?;
    caller.stack.push_double(2.0)?;
    let mut destination = FrameState::default();
    destination.reset(&class, &method, vec![Value::Int(99); 6])?;
    CallParameters::Stack(2).initialize(&mut destination, &class, &method, Some(&mut caller))?;
    assert_eq!(19, caller.stack.pop_int()?);
    assert!(caller.stack.is_empty());
    assert_eq!(42, destination.locals.get_long(0)?);
    assert_eq!(Value::Unused, destination.locals.get(1)?);
    assert_eq!(Value::Double(2.0), destination.locals.get(2)?);
    for index in [3, 4, 5] {
        assert_eq!(Value::Unused, destination.locals.get(index)?);
    }
    assert!(destination.locals.get(6).is_err());
    assert!(destination.stack.is_empty());
    Ok(())
}

#[tokio::test]
async fn test_batch_preserves_locals_stack_and_branches() -> Result<()> {
    let (thread, frame, mut state) = batch_test_frame(|_| {
        vec![
            Instruction::Iconst_0,
            Instruction::Iload_0,
            Instruction::Ifeq(11),
            Instruction::Iinc(0, -1),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Goto(-9),
            Instruction::Ireturn,
        ]
    })?;

    // The loop must stop at a batch boundary before finishing the method.
    let mut result = frame.execute_batch(&thread, &mut state).await?;
    assert_eq!(ExecutionResult::Continue, result);
    for _ in 0..100 {
        result = frame.execute_batch(&thread, &mut state).await?;
        if result != ExecutionResult::Continue {
            break;
        }
    }
    assert_eq!(ExecutionResult::Return(Some(Value::Int(1_000))), result);
    assert_eq!(13, frame.program_counter());
    Ok(())
}

#[tokio::test]
async fn test_yielded_conditional_resumes_at_the_correct_byte_offset() -> Result<()> {
    for (condition, next_pc, expected) in [(0, 5, 11), (1, 8, 22)] {
        let (thread, frame, mut state) = batch_test_frame(|_| {
            vec![
                Instruction::Bipush(condition),
                Instruction::Ifne(6),
                Instruction::Bipush(11),
                Instruction::Ireturn,
                Instruction::Bipush(22),
                Instruction::Ireturn,
            ]
        })?;
        // A yielded opcode has already consumed its budget, but has not popped operands.
        state.stack.push_int(i32::from(condition))?;
        frame.set_program_counter(2);
        let count = thread.instruction_count();
        assert_eq!(
            ExecutionResult::Continue,
            frame.resume_batch(&mut state, BatchExit::Yield).await?
        );
        assert_eq!(next_pc, frame.program_counter());
        assert_eq!(count, thread.instruction_count());
        assert_eq!(
            ExecutionResult::Return(Some(Value::Int(expected))),
            frame.execute_batch(&thread, &mut state).await?
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_batch_stops_at_return() -> Result<()> {
    let (thread, frame, mut state) =
        batch_test_frame(|_| vec![Instruction::Iconst_1, Instruction::Ireturn])?;
    assert_eq!(
        ExecutionResult::Return(Some(Value::Int(1))),
        frame.execute_batch(&thread, &mut state).await?
    );
    assert_eq!(1, frame.program_counter());
    Ok(())
}

#[tokio::test]
async fn test_batches_yield_with_sync_and_ready_async_handlers() -> Result<()> {
    for ready_async in [false, true] {
        let (thread, frame, mut state) = batch_test_frame(|class_index| {
            if ready_async {
                // instanceof null uses an async handler that completes without awaiting.
                vec![
                    Instruction::Aconst_null,
                    Instruction::Instanceof(class_index),
                    Instruction::Pop,
                    Instruction::Goto(-5),
                ]
            } else {
                vec![Instruction::Goto(0)]
            }
        })?;

        {
            // Disable Tokio's implicit mutex budget to check the interpreter's own budget.
            // Use a finite number of batches so a missing explicit yield fails, not hangs.
            let mut execution = std::pin::pin!(tokio::task::unconstrained(async {
                for _ in 0..64 {
                    assert_eq!(
                        ExecutionResult::Continue,
                        frame.execute_batch(&thread, &mut state).await?
                    );
                }
                Ok::<(), crate::Error>(())
            }));
            let mut context = Context::from_waker(Waker::noop());
            assert!(execution.as_mut().poll(&mut context).is_pending());
        }

        // Cancelling a yielded batch ends the mutable borrow, and the frame can resume.
        assert_eq!(
            ExecutionResult::Continue,
            frame.execute_batch(&thread, &mut state).await?
        );
    }
    Ok(())
}

async fn get_class(class_name: &str) -> Result<(Arc<VM>, Arc<Thread>, Arc<Class>)> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_path = cargo_manifest.join("..").join("classes");
    let class_path = ClassPath::from(&[classes_path]);
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .build()?;
    let vm = VM::new(configuration).await?;
    let weak_vm = Arc::downgrade(&vm);
    let thread = Thread::new(&weak_vm, 3);
    let class = thread.class(class_name).await?;
    Ok((vm, thread, class))
}

#[tokio::test]
async fn test_execute() -> Result<()> {
    let (_vm, thread, class) = get_class("java.lang.Math").await?;
    let method = class.method("addExact", "(II)I").expect("method not found");
    let parameters = vec![Value::Int(1), Value::Int(2)];
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let result = frame.execute(parameters).await?;
    assert!(matches!(result, Some(Value::Int(3))));
    Ok(())
}

#[tokio::test]
async fn allocation_class_cache_preserves_failed_recursive_initialization() -> Result<()> {
    let (_vm, thread, mut frame) = crate::test::frame().await?;
    let index = Arc::get_mut(frame.class_mut())
        .expect("private fixture")
        .constant_pool_mut()
        .add_class("Minimum")?;
    let class = thread
        .load_referenced_class(
            frame.class(),
            frame.class().constant_pool().try_get_class(index)?,
        )
        .await?;
    assert!(matches!(
        class.begin_initialization(thread.id())?,
        ristretto_classloader::InitializationAction::ShouldInitialize
    ));
    assert!(Arc::ptr_eq(
        &frame.allocation_class(&thread, index).await?,
        &class
    ));
    assert!(frame.allocation_class.get().is_none());
    class.fail_initialization("fixture initialization failed".into())?;
    assert!(frame.allocation_class(&thread, index).await.is_err());
    assert!(frame.allocation_class.get().is_none());
    Ok(())
}

#[tokio::test]
async fn allocation_class_cache_is_scoped_to_the_referring_pool() -> Result<()> {
    let (_vm, thread, mut frame) = crate::test::frame().await?;
    let mut replacement = frame.class().class_file().clone();
    let pool = Arc::get_mut(frame.class_mut())
        .expect("private fixture")
        .constant_pool_mut();
    let index = pool.add_class("Minimum")?;
    let other_index = pool.add_class("java/lang/Object")?;
    let original = frame.allocation_class(&thread, index).await?;
    assert!(Arc::ptr_eq(
        &frame.allocation_class(&thread, index).await?,
        &original
    ));
    assert_eq!(
        frame.allocation_class(&thread, other_index).await?.name(),
        "java/lang/Object"
    );
    assert_eq!(
        replacement.constant_pool.add_class("java/lang/Object")?,
        index
    );
    let other = Class::from(None, replacement)?;
    frame.reset(&other, &other.try_get_method("test", "()V")?);
    assert!(frame.allocation_class.get().is_none());
    assert_eq!(
        frame.allocation_class(&thread, index).await?.name(),
        "java/lang/Object"
    );
    let _ = frame.class_mut();
    assert!(frame.allocation_class.get().is_none());
    Ok(())
}

#[tokio::test]
async fn test_reused_metadata_resets_pc_and_class_references() -> Result<()> {
    let (vm, _thread, mut frame) = crate::test::frame().await?;
    let original_class = frame.class().clone();
    let original_method = frame.method().clone();
    let methods = vm.method_ref_cache().for_class(&original_class);
    let fields = vm.field_ref_cache().for_class(&original_class);
    assert!(std::ptr::eq(frame.method_refs()?, methods.as_ref()));
    assert!(std::ptr::eq(frame.field_refs()?, fields.as_ref()));
    frame.instruction_index.store(17, Ordering::Relaxed);
    frame.reset(&original_class, &original_method);
    assert_eq!(0, frame.program_counter());
    assert!(std::ptr::eq(frame.method_refs()?, methods.as_ref()));
    let mut definition = original_class.class_file().clone();
    definition.this_class = definition.constant_pool.add_class("OtherFrameClass")?;
    let other = Class::from(None, definition)?;
    let method = other.try_get_method("test", "()V")?;
    frame.reset(&other, &method);
    assert!(!std::ptr::eq(frame.method_refs()?, methods.as_ref()));
    assert!(!std::ptr::eq(frame.field_refs()?, fields.as_ref()));
    assert!(Arc::ptr_eq(frame.method(), &method));
    Ok(())
}

#[tokio::test]
async fn test_reset_same_method_clears_invalidated_field_and_alloc_refs() -> Result<()> {
    let (vm, thread, mut frame) = crate::test::frame().await?;
    let mut def = frame.class().class_file().clone();
    let obj_idx = def.constant_pool.add_class("java/lang/Object")?;
    let original_class = Class::from(None, def)?;
    let original_method = original_class.try_get_method("test", "()V")?;
    frame.reset(&original_class, &original_method);
    let fields = vm.field_ref_cache().for_class(&original_class);
    let allocs = vm.alloc_ref_cache().for_class(&original_class);
    assert!(std::ptr::eq(frame.field_refs()?, fields.as_ref()));
    assert!(std::ptr::eq(frame.alloc_refs()?, allocs.as_ref()));
    let _ = frame.allocation_class(&thread, obj_idx).await?;
    assert!(frame.allocation_class.get().is_some());

    // Invalidate field_refs and alloc_refs while keeping method_refs valid.
    vm.field_ref_cache().clear();
    vm.alloc_ref_cache().clear();
    frame.instruction_index.store(9, Ordering::Relaxed);
    frame.reset_same_method();

    assert_eq!(0, frame.program_counter());
    assert!(frame.allocation_class.get().is_none());
    assert!(!std::ptr::eq(frame.field_refs()?, fields.as_ref()));
    assert!(!std::ptr::eq(frame.alloc_refs()?, allocs.as_ref()));
    Ok(())
}

#[tokio::test]
async fn test_method_call_equality() -> Result<()> {
    let (_vm, _thread, frame) = crate::test::frame().await?;
    let call = MethodCall {
        intrinsic: IntrinsicBinding::Unresolved,
        class: frame.class().clone(),
        method: frame.method().clone(),
        parameters: vec![Value::Int(42)].into(),
        has_return_type: true,
    };
    let same_call = MethodCall {
        intrinsic: IntrinsicBinding::Unresolved,
        class: frame.class().clone(),
        method: frame.method().clone(),
        parameters: vec![Value::Int(42)].into(),
        has_return_type: true,
    };

    assert_eq!(call, same_call);
    Ok(())
}

#[tokio::test]
async fn test_with_parameters_rejects_too_many_local_slots() -> Result<()> {
    let (_vm, _thread, frame) = crate::test::frame().await?;
    let result = FrameState::default().reset(frame.class(), frame.method(), [Value::Int(1)]);

    assert!(matches!(result, Err(InternalError(message)) if message ==
        "Method parameters require 1 local-variable slots, but Test.test()V declares 0"));
    Ok(())
}

#[test]
fn test_adjust_parameters() {
    let parameters = vec![
        Value::Int(1),
        Value::Long(2),
        Value::Float(3.0),
        Value::Double(4.0),
    ];
    let mut locals = LocalVariables::with_max_size(0);
    assert_eq!(6, locals.reset(parameters, 8));
    assert_eq!(
        (0..8)
            .map(|index| locals.get(index).unwrap())
            .collect::<Vec<_>>(),
        vec![
            Value::Int(1),
            Value::Long(2),
            Value::Unused,
            Value::Float(3.0),
            Value::Double(4.0),
            Value::Unused,
            Value::Unused,
            Value::Unused,
        ]
    );
}

#[test]
fn test_intrinsic_binding_debug() {
    use crate::intrinsic_methods::BoundIntrinsic;

    assert_eq!(format!("{:?}", IntrinsicBinding::Unresolved), "Unresolved");
    assert_eq!(
        format!("{:?}", IntrinsicBinding::Resolved(None)),
        "Resolved(None)"
    );
    assert_eq!(
        format!(
            "{:?}",
            IntrinsicBinding::Resolved(Some(BoundIntrinsic::CustomSync(2)))
        ),
        "Resolved(Some(CustomSync(2)))"
    );
}
