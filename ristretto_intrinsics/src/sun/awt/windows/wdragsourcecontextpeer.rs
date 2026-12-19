use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{CursorKind, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WDragSourceContextPeer.createDragSource(Ljava/awt/Component;Ljava/awt/datatransfer/Transferable;Ljava/awt/event/InputEvent;I[JLjava/util/Map;)J",
    Any
)]
pub fn create_drag_source<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format_map = parameters.pop_reference()?;
    let _formats = parameters.pop_reference()?;
    let _actions = parameters.pop_int()?;
    let _trigger = parameters.pop_reference()?;
    let _transferable = parameters.pop_reference()?;
    let _component = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(win_state.next_handle())))
}

#[intrinsic_method(
    "sun/awt/windows/WDragSourceContextPeer.doDragDrop(JLjava/awt/Cursor;[IIIII)V",
    Any
)]
pub async fn do_drag_drop<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _image_height = parameters.pop_int()?;
    let _image_width = parameters.pop_int()?;
    let _image_data = parameters.pop_reference()?;
    let _cursor = parameters.pop_reference()?;
    let _native_ctxt = parameters.pop_long()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if !this.is_null() {
        // Notify Java dragDropFinished(false, DnDConstants.ACTION_NONE, 0, 0) so drag completes cleanly
        let _ = thread
            .invoke(
                "sun/awt/dnd/SunDragSourceContextPeer",
                "dragDropFinished(ZIII)V",
                &[
                    this,
                    Value::from(false),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WDragSourceContextPeer.setNativeCursor(JLjava/awt/Cursor;I)V",
    Any
)]
pub fn set_native_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cursor_type = parameters.pop_int()?;
    let _cursor = parameters.pop_reference()?;
    let _native_ctxt = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let kind = CursorKind::from_awt_type(cursor_type);
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        *ws.current_cursor.write() = kind;
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(wid) = backend.focused_window()
    {
        let _ = backend.set_cursor(wid, kind);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdragsourcecontextpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let handle = create_drag_source(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(1),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?
        .expect("handle")
        .as_i64()?;
        assert!(handle > 0);
        assert_eq!(
            do_drag_drop(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .await?,
            None
        );
        assert_eq!(
            set_native_cursor(
                thread,
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Object(None),
                    Value::Int(0)
                ]),
            )?,
            None
        );
        Ok(())
    }
}
