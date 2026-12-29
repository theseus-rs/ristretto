use crate::jdk::internal::misc::signal::{
    dispatch_raised_signal, find_signal_number, install_signal_handler,
};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/misc/Signal.findSignal(Ljava/lang/String;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn find_signal<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signal_name_val = parameters.pop()?;
    if signal_name_val.is_null() {
        return Err(NullPointerException(Some("signal name is null".to_string())).into());
    }
    let signal_name = signal_name_val.as_string()?;
    Ok(Some(Value::Int(find_signal_number(&signal_name))))
}

#[intrinsic_method("sun/misc/Signal.handle0(IJ)J", LessThanOrEqual(JAVA_8))]
pub fn handle_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handler = parameters.pop_long()?;
    let signal = parameters.pop_int()?;
    let vm = thread.vm()?;
    let previous = install_signal_handler(&*vm, signal, handler)?;
    Ok(Some(Value::Long(previous)))
}

#[intrinsic_method("sun/misc/Signal.raise0(I)V", LessThanOrEqual(JAVA_8))]
pub async fn raise_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signal = parameters.pop_int()?;
    dispatch_raised_signal(&thread, signal, "sun/misc/Signal").await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jdk::internal::misc::signal::JAVA_SIGNAL_HANDLER;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_find_signal() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let int_name = "INT".to_object(&thread).await?;
        let result = find_signal(thread.clone(), Parameters::new(vec![int_name]))?;
        assert_eq!(result, Some(Value::Int(2)));

        let unknown = "UNKNOWN_SIGNAL".to_object(&thread).await?;
        let result = find_signal(thread.clone(), Parameters::new(vec![unknown]))?;
        assert_eq!(result, Some(Value::Int(-1)));

        let null_res = find_signal(thread, Parameters::new(vec![Value::Object(None)]));
        assert!(matches!(
            null_res,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_handle_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let term = find_signal_number("TERM");
        let previous = handle_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(term), Value::Long(JAVA_SIGNAL_HANDLER)]),
        )?;
        assert!(
            previous == Some(Value::Long(0)) || previous == Some(Value::Long(JAVA_SIGNAL_HANDLER))
        );
        let restored = handle_0(
            thread,
            Parameters::new(vec![Value::Int(term), Value::Long(0)]),
        )?;
        assert_eq!(restored, Some(Value::Long(JAVA_SIGNAL_HANDLER)));
        Ok(())
    }

    #[tokio::test]
    async fn test_raise_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = raise_0(thread, Parameters::new(vec![Value::Int(0)])).await?;
        assert_eq!(result, None);
        Ok(())
    }
}
