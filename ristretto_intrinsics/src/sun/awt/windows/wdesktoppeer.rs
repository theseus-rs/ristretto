use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DesktopAction, JavaObject, Parameters, Result, Thread};
use std::path::Path;
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WDesktopPeer.ShellExecute(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn shell_execute<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let verb_val = parameters.pop()?;
    let target_val = parameters.pop()?;
    if target_val.is_null() {
        let err = "Target path or URI is null".to_object(&thread).await?;
        return Ok(Some(err));
    }
    let target = target_val.as_string()?;
    let verb = if verb_val.is_null() {
        "open".to_string()
    } else {
        verb_val.as_string()?
    };
    let action = match verb.to_ascii_lowercase().as_str() {
        "edit" => DesktopAction::Edit(target),
        "print" => DesktopAction::Print(target),
        "mail" => DesktopAction::Mail(target),
        "browse" => DesktopAction::Browse(target),
        _ => {
            if target.starts_with("mailto:") {
                DesktopAction::Mail(target)
            } else if target.starts_with("http://") || target.starts_with("https://") {
                DesktopAction::Browse(target)
            } else {
                DesktopAction::Open(target)
            }
        }
    };
    let vm = thread.vm()?;
    let ok = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.desktop_action(action)?
    } else {
        false
    };
    if ok {
        Ok(Some(Value::Object(None)))
    } else {
        let msg = "Desktop action unsupported or failed"
            .to_object(&thread)
            .await?;
        Ok(Some(msg))
    }
}

#[intrinsic_method(
    "sun/awt/windows/WDesktopPeer.getDefaultBrowser()Ljava/lang/String;",
    Any
)]
pub fn get_default_browser<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Returning null directs WDesktopPeer.launchUriInBrowser to fall back to ShellExecute(uri, "open").
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/awt/windows/WDesktopPeer.init()V", GreaterThanOrEqual(JAVA_11))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WDesktopPeer.moveToTrash(Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn move_to_trash<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let jpath = parameters.pop()?;
    if jpath.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let path_str = jpath.as_string()?;
    let path = Path::new(&path_str);
    let vm = thread.vm()?;
    crate::sandbox::check_file_delete(vm.as_ref(), path)?;
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path).is_ok()
    } else if path.exists() {
        std::fs::remove_file(path).is_ok()
    } else {
        false
    };
    Ok(Some(Value::from(removed)))
}

#[intrinsic_method(
    "sun/awt/windows/WDesktopPeer.setSuddenTerminationEnabled(Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_sudden_termination_enabled<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enabled = parameters.pop_bool()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdesktoppeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_default_browser(thread.clone(), Parameters::default())?,
            Some(Value::Object(None))
        );
        assert_eq!(
            set_sudden_termination_enabled(
                thread.clone(),
                Parameters::new(vec![Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            move_to_trash(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::from(false))
        );
        assert!(
            shell_execute(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await?
            .is_some()
        );
        Ok(())
    }
}
