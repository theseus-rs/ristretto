use crate::Error::{JavaError, Throwable};
use crate::JavaError::NullPointerException;
use crate::frame::Frame;
use crate::operand_stack::OperandStack;
use crate::thread::Thread;
use crate::{Error, Result};
use ristretto_classloader::Value;
use ristretto_types::Assignable;

/// # References
///
/// - [JVMS §6.5.athrow](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.athrow)
#[inline]
pub(crate) fn athrow(stack: &mut OperandStack) -> Result<()> {
    let throwable = stack.pop()?;
    if throwable.is_null() {
        return Err(NullPointerException(None).into());
    }
    // Return the exception to the caller and let the frame error handler deal with it
    Err(Throwable(throwable))
}

/// Process the throwable and return the next instruction to execute; if there is no exception
/// handler, the exception is returned as an error.
///
/// # References
///
/// - [JVMS §4.7.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.3)
/// - [JVMS §6.5.athrow](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.athrow)
pub(crate) async fn process_throwable(
    frame: &Frame,
    stack: &mut OperandStack,
    throwable: Value,
) -> Result<usize> {
    let exception_table = frame.method().exception_table();
    if exception_table.is_empty() {
        return Err(Throwable(throwable));
    }
    let thread = frame.thread()?;
    let throwable_class = {
        let throwable_object = throwable.as_object_ref()?;
        throwable_object.class().clone()
    };
    let class = frame.class();
    let constant_pool = frame.constant_pool();
    let program_counter = u16::try_from(frame.program_counter())?;

    for exception_table_entry in exception_table {
        if !exception_table_entry.range_pc.contains(&program_counter) {
            continue;
        }

        // If the catch_type is 0, the exception handler matches any exception.
        // This is used to implement finally blocks.
        // See: https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.3
        // See: https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-3.html#jvms-3.13
        let matching_exception_handler = if exception_table_entry.catch_type == 0 {
            true
        } else {
            let exception_class_name =
                constant_pool.try_get_class(exception_table_entry.catch_type)?;
            let exception_class = match thread
                .load_referenced_class(class, exception_class_name)
                .await
            {
                Ok(class) => class,
                Err(error) => {
                    let error = match error {
                        Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(
                            name,
                        )) => crate::JavaError::NoClassDefFoundError(name).into(),
                        error => error,
                    };
                    // Lookup failure propagates to the caller. Re-entering this
                    // table would allow a later catch-all to swallow a linkage error.
                    return Err(Throwable(convert_error_to_throwable(&thread, error).await?));
                }
            };
            exception_class
                .is_assignable_from(thread.as_ref(), &throwable_class)
                .await?
        };

        if matching_exception_handler {
            let handler_program_counter = usize::from(exception_table_entry.handler_pc);
            stack.clear();
            stack.push(throwable)?;
            return Ok(handler_program_counter);
        }
    }

    // If no exception handler is found, an error containing the throwable is returned
    Err(Throwable(throwable))
}

/// Convert native Rust errors to Java throwable.
///
/// # Errors
///
/// if the error cannot be converted to a throwable
pub(crate) async fn convert_error_to_throwable(thread: &Thread, error: Error) -> Result<Value> {
    if matches!(
        error,
        Error::Exit(_) | Error::ContinuationYield | Error::ContinuationPreempt { .. }
    ) {
        return Err(error);
    }
    // Propagation of an existing owner needs no Java execution or stack allocation.
    let error = match error {
        Throwable(throwable) => return Ok(throwable),
        error => error,
    };
    let is_oom = matches!(error, JavaError(crate::JavaError::OutOfMemoryError(_)));
    if matches!(
        &error,
        JavaError(crate::JavaError::OutOfMemoryError(message)) if message == "Java heap space"
    ) && let Some(emergency) = thread.vm()?.out_of_memory_error()
    {
        return Ok(emergency);
    }
    // Keep the cold construction state off every interpreter/dispatch future's
    // inline storage. Existing throwables and emergency OOM avoid this allocation.
    match crate::native_stack::with_exception_stack(Box::pin(convert_new_error_to_throwable(
        thread, error,
    )))
    .await
    {
        Ok(throwable) => Ok(throwable),
        Err(err) => {
            if is_oom && let Some(emergency) = thread.vm()?.out_of_memory_error() {
                return Ok(emergency);
            }
            Err(err)
        }
    }
}

async fn convert_new_error_to_throwable(thread: &Thread, error: Error) -> Result<Value> {
    if matches!(error, JavaError(NullPointerException(None))) {
        return thread
            .object(
                "java/lang/NullPointerException",
                "Ljava/lang/String;",
                &[Value::Object(None)],
            )
            .await;
    }

    let (class_name, message) = match error {
        JavaError(java_error) => {
            let class_name = java_error.class_name().to_string();
            let message = java_error.message();
            (class_name, message)
        }
        Throwable(throwable) => return Ok(throwable),
        _ => {
            let msg = error.to_string();
            ("java.lang.InternalError".to_string(), msg)
        }
    };

    let throwable = thread
        .object(class_name, "Ljava/lang/String;", &[message])
        .await?;
    Ok(throwable)
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::java_object::JavaObject;

    #[tokio::test]
    async fn test_process_throwable() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = "foo".to_object(&thread).await?;
        let result = thread
            .invoke(
                "java.lang.Integer",
                "parseInt(Ljava/lang/String;)I",
                &[value],
            )
            .await;
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn missing_catch_class_propagates_linkage_error_past_catch_all() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
        use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
        use std::sync::Arc;
        let (_vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("MissingCatchResolution")?;
        let missing = pool.add_class("NoSuchCatchClass")?;
        let method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("run")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: pool.add_utf8("Code")?,
                max_stack: 1,
                max_locals: 0,
                code: vec![
                    Instruction::Aconst_null,
                    Instruction::Athrow,
                    Instruction::Pop,
                    Instruction::Return,
                ],
                exception_table: [missing, 0]
                    .into_iter()
                    .map(|catch_type| ExceptionTableEntry {
                        range_pc: 0..2,
                        handler_pc: 2,
                        catch_type,
                    })
                    .collect(),
                attributes: vec![],
            }],
        };
        let class = ristretto_classloader::Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_5,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            },
        )?;
        let frame = Frame::new(
            &Arc::downgrade(&thread),
            &class,
            &class.try_get_method("run", "()V")?,
        );
        let throwable = thread
            .object("java/lang/NullPointerException", "", &[] as &[Value])
            .await?;
        let mut stack = OperandStack::with_max_size(1);
        let Err(Throwable(error)) = process_throwable(&frame, &mut stack, throwable).await else {
            panic!("catch resolution must propagate its linkage error");
        };
        assert_eq!(
            error.as_object_ref()?.class().name(),
            "java/lang/NoClassDefFoundError"
        );
        Ok(())
    }

    #[tokio::test]
    async fn convert_error_preserves_non_heap_oom_message() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm_limit = convert_error_to_throwable(
            &thread,
            JavaError(crate::JavaError::OutOfMemoryError(
                "Requested array size exceeds VM limit".to_string(),
            )),
        )
        .await?;
        assert_eq!(
            vm_limit
                .as_object_ref()?
                .value("detailMessage")?
                .as_string()?,
            "Requested array size exceeds VM limit"
        );
        let heap = convert_error_to_throwable(
            &thread,
            JavaError(crate::JavaError::OutOfMemoryError(
                "Java heap space".to_string(),
            )),
        )
        .await?;
        assert_eq!(
            heap.as_object_ref()?.value("detailMessage")?.as_string()?,
            "Java heap space"
        );
        Ok(())
    }
}
