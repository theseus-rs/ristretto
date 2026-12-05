use crate::management::dcmd;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const PKG: &str = "sun/management";

#[intrinsic_method(
    "sun/management/DiagnosticCommandImpl.executeDiagnosticCommand(Ljava/lang/String;)Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn execute_diagnostic_command<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::execute_diagnostic_command(&thread, parameters).await
}

#[intrinsic_method(
    "sun/management/DiagnosticCommandImpl.getDiagnosticCommandInfo([Ljava/lang/String;)[Lsun/management/DiagnosticCommandInfo;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_diagnostic_command_info<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::get_diagnostic_command_info(&thread, parameters, PKG).await
}

#[intrinsic_method(
    "sun/management/DiagnosticCommandImpl.getDiagnosticCommands()[Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_diagnostic_commands<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::get_diagnostic_commands(&thread).await
}

#[intrinsic_method(
    "sun/management/DiagnosticCommandImpl.setNotificationEnabled(Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_notification_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::set_notification_enabled(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::FlatReference;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_java8_diagnostic_commands() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let cmds = get_diagnostic_commands(thread.clone(), Parameters::default())
            .await?
            .expect("commands");
        let infos = get_diagnostic_command_info(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), cmds]),
        )
        .await?
        .expect("infos");
        let info_ref = infos.as_reference()?;
        let FlatReference::Array(arr) = &*info_ref else {
            panic!("expected DiagnosticCommandInfo[]");
        };
        assert!(!arr.is_empty());

        let cmd = "VM.uptime".to_object(&thread).await?;
        let out = execute_diagnostic_command(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), cmd]),
        )
        .await?
        .expect("out")
        .as_string()?;
        assert!(out.ends_with("s\n"));

        assert!(
            set_notification_enabled(
                thread,
                Parameters::new(vec![Value::Object(None), Value::from(false)]),
            )?
            .is_none()
        );
        Ok(())
    }
}
