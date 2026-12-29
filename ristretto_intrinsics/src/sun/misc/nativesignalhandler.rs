use crate::jdk::internal::misc::signal::JAVA_SIGNAL_HANDLER;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/misc/NativeSignalHandler.handle0(IJ)V", LessThanOrEqual(JAVA_8))]
pub async fn handle_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handler = parameters.pop_long()?;
    let number = parameters.pop_int()?;
    // `SIG_DFL` (0) and `SIG_IGN` (1) are safe no-ops inside the VM; `JAVA_SIGNAL_HANDLER` (2)
    // dispatches through `sun.misc.Signal.dispatch`.
    if number > 0 && handler == JAVA_SIGNAL_HANDLER {
        thread
            .invoke("sun/misc/Signal", "dispatch(I)V", &[Value::Int(number)])
            .await?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_handle_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = handle_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(2), Value::Long(0)]),
        )
        .await?;
        assert_eq!(result, None);
        // Exercise JAVA_SIGNAL_HANDLER dispatch branch
        let _ = handle_0(
            thread,
            Parameters::new(vec![Value::Int(10), Value::Long(JAVA_SIGNAL_HANDLER)]),
        )
        .await;
        Ok(())
    }
}
