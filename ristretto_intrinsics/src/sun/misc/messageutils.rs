use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/misc/MessageUtils.toStderr(Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn to_stderr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arg = parameters.pop()?;
    let text = if arg.is_null() {
        "null".to_string()
    } else {
        arg.as_string()?
    };
    let vm = thread.vm()?;
    let stderr = vm.stderr();
    let mut writer = stderr.lock().await;
    let _ = writer.write_all(text.as_bytes());
    let _ = writer.flush();
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/MessageUtils.toStdout(Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn to_stdout<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arg = parameters.pop()?;
    let text = if arg.is_null() {
        "null".to_string()
    } else {
        arg.as_string()?
    };
    let vm = thread.vm()?;
    let stdout = vm.stdout();
    let mut writer = stdout.lock().await;
    let _ = writer.write_all(text.as_bytes());
    let _ = writer.flush();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_to_stderr() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_result =
            to_stderr(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(null_result, None);

        let message = "err-msg".to_object(&thread).await?;
        let result = to_stderr(thread, Parameters::new(vec![message])).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_to_stdout() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_result =
            to_stdout(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(null_result, None);

        let message = "out-msg".to_object(&thread).await?;
        let result = to_stdout(thread, Parameters::new(vec![message])).await?;
        assert_eq!(result, None);
        Ok(())
    }
}
