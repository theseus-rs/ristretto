use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DesktopAction, Parameters, Result, Thread};
use std::sync::Arc;

const ACTION_BROWSE: i32 = 1;
const ACTION_EDIT: i32 = 2;
const ACTION_PRINT: i32 = 3;
const ACTION_MAIL: i32 = 4;

fn dispatch_desktop<T: Thread + 'static>(
    thread: &Arc<T>,
    target: String,
    action: i32,
) -> Result<i32> {
    let vm = thread.vm()?;
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(-1);
    };
    let req = match action {
        ACTION_BROWSE => DesktopAction::Browse(target),
        ACTION_EDIT => DesktopAction::Edit(target),
        ACTION_PRINT => DesktopAction::Print(target),
        ACTION_MAIL => DesktopAction::Mail(target),
        // ACTION_OPEN and fallback
        _ => DesktopAction::Open(target),
    };
    let ok = backend.desktop_action(req)?;
    Ok(if ok { 0 } else { -1 })
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDesktopPeer._lsOpenFile(Ljava/lang/String;ILjava/lang/String;)I",
    Any
)]
pub fn ls_open_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _app_name = parameters.pop()?;
    let action = parameters.pop_int()?;
    let path = parameters.pop()?;
    if path.is_null() {
        return Ok(Some(Value::Int(-1)));
    }
    let path_str = path.as_string()?;
    let rc = dispatch_desktop(&thread, path_str, action)?;
    Ok(Some(Value::Int(rc)))
}

#[intrinsic_method("sun/lwawt/macosx/CDesktopPeer._lsOpenURI(Ljava/lang/String;I)I", Any)]
pub fn ls_open_uri<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let action = parameters.pop_int()?;
    let uri = parameters.pop()?;
    if uri.is_null() {
        return Ok(Some(Value::Int(-1)));
    }
    let uri_str = uri.as_string()?;
    let rc = dispatch_desktop(&thread, uri_str, action)?;
    Ok(Some(Value::Int(rc)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ls_open_file() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            ls_open_file(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Object(None),
                ]),
            )?,
            Some(Value::Int(-1))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_ls_open_uri() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            ls_open_uri(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Int(1)]),
            )?,
            Some(Value::Int(-1))
        );
        Ok(())
    }
}
