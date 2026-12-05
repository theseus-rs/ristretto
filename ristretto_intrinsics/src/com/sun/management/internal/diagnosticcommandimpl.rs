use crate::management::dcmd;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const PKG: &str = "com/sun/management/internal";

#[intrinsic_method(
    "com/sun/management/internal/DiagnosticCommandImpl.executeDiagnosticCommand(Ljava/lang/String;)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn execute_diagnostic_command<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::execute_diagnostic_command(&thread, parameters).await
}

#[intrinsic_method(
    "com/sun/management/internal/DiagnosticCommandImpl.getDiagnosticCommandInfo([Ljava/lang/String;)[Lcom/sun/management/internal/DiagnosticCommandInfo;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_diagnostic_command_info<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::get_diagnostic_command_info(&thread, parameters, PKG).await
}

#[intrinsic_method(
    "com/sun/management/internal/DiagnosticCommandImpl.getDiagnosticCommands()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_diagnostic_commands<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    dcmd::get_diagnostic_commands(&thread).await
}

#[intrinsic_method(
    "com/sun/management/internal/DiagnosticCommandImpl.setNotificationEnabled(Z)V",
    GreaterThanOrEqual(JAVA_11)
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
    async fn test_diagnostic_commands() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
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

        let help_cmd = "help VM.version".to_object(&thread).await?;
        let help_out = execute_diagnostic_command(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), help_cmd]),
        )
        .await?
        .expect("output")
        .as_string()?;
        assert!(help_out.contains("VM.version"));

        let ver_cmd = "VM.version".to_object(&thread).await?;
        let ver_out = execute_diagnostic_command(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), ver_cmd]),
        )
        .await?
        .expect("output")
        .as_string()?;
        assert!(ver_out.contains("Ristretto"));

        assert!(
            set_notification_enabled(
                thread,
                Parameters::new(vec![Value::Object(None), Value::from(true)]),
            )?
            .is_none()
        );
        Ok(())
    }
}
