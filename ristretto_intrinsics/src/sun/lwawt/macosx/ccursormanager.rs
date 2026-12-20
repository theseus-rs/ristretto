use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use portable_atomic::Ordering;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{CursorKind, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CCursorManager.nativeGetCursorPosition()Ljava/awt/geom/Point2D;",
    Any
)]
pub async fn native_get_cursor_position<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let (x, y) = AwtDisplayState::backend(vm.as_ref()).map_or_else(
        || {
            AwtDisplayState::try_for_vm(vm.as_ref()).map_or((0, 0), |s| {
                let (px, py, _) = *s.last_pointer.read();
                (px, py)
            })
        },
        |b| b.pointer_position(),
    );
    let pt = thread
        .object(
            "java/awt/geom/Point2D$Double",
            "DD",
            &[Value::Double(f64::from(x)), Value::Double(f64::from(y))],
        )
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CCursorManager.nativeSetAllowsCursorSetInBackground(Z)V",
    Any
)]
pub fn native_set_allows_cursor_set_in_background<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let allows = parameters.pop_bool()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .allows_cursor_in_bg
        .store(allows, Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CCursorManager.nativeSetBuiltInCursor(ILjava/lang/String;)V",
    Any
)]
pub fn native_set_built_in_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _name = parameters.pop()?;
    let cursor_type = parameters.pop_int()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let kind = CursorKind::from_awt_type(cursor_type);
        if let Some(wid) = backend.focused_window() {
            let _ = backend.set_cursor(wid, kind);
        } else {
            for wid in backend.window_list() {
                let _ = backend.set_cursor(wid, kind);
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CCursorManager.nativeSetCustomCursor(JDD)V", Any)]
pub fn native_set_custom_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_double()?;
    let _x = parameters.pop_double()?;
    let img_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let kind = CursorKind::Custom(img_ptr.cast_unsigned());
        if let Some(wid) = backend.focused_window() {
            let _ = backend.set_cursor(wid, kind);
        } else {
            for wid in backend.window_list() {
                let _ = backend.set_cursor(wid, kind);
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cursor_manager() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let pos = native_get_cursor_position(thread.clone(), Parameters::default())
            .await?
            .expect("point");
        assert!(!pos.is_null());
        assert_eq!(
            native_set_allows_cursor_set_in_background(
                thread.clone(),
                Parameters::new(vec![Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            native_set_built_in_cursor(
                thread.clone(),
                Parameters::new(vec![Value::Int(12), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_set_custom_cursor(
                thread,
                Parameters::new(vec![Value::Long(1), Value::Double(0.0), Value::Double(0.0)]),
            )?,
            None
        );
        Ok(())
    }
}
