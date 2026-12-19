use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::peer_hwnd;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WMouseInfoPeer.fillPointWithCoords(Ljava/awt/Point;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn fill_point_with_coords<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let point = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let (px, py) = AwtDisplayState::backend(vm.as_ref()).map_or((0, 0), |b| b.pointer_position());
    if !point.is_null() {
        let mut obj = point.as_object_mut()?;
        let _ = obj.set_value("x", Value::Int(px));
        let _ = obj.set_value("y", Value::Int(py));
    }
    let mut screen_idx = 0i32;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        for (i, s) in backend.screens().iter().enumerate() {
            if px >= s.x
                && py >= s.y
                && px < s.x.saturating_add(s.width.cast_signed())
                && py < s.y.saturating_add(s.height.cast_signed())
            {
                screen_idx = i32::try_from(i).unwrap_or(0);
                break;
            }
        }
    }
    Ok(Some(Value::Int(screen_idx)))
}

#[intrinsic_method(
    "sun/awt/windows/WMouseInfoPeer.isWindowUnderMouse(Ljava/awt/Window;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_window_under_mouse<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop()?;
    let _this = parameters.pop().ok();
    if window.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let vm = thread.vm()?;
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(Some(Value::from(false)));
    };
    let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) else {
        return Ok(Some(Value::from(false)));
    };
    let peer_val = window
        .as_object_ref()
        .ok()
        .and_then(|o| o.value("peer").ok())
        .unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&peer_val);
    if hwnd == 0 {
        return Ok(Some(Value::from(false)));
    }
    let (px, py) = backend.pointer_position();
    let under = state
        .window_screen_bounds(hwnd)
        .is_some_and(|(x, y, w, h)| {
            px >= x
                && py >= y
                && px < x.saturating_add(w.cast_signed())
                && py < y.saturating_add(h.cast_signed())
        });
    Ok(Some(Value::from(under)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wmouseinfopeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            fill_point_with_coords(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Int(0))
        );
        assert_eq!(
            is_window_under_mouse(thread, Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::from(false))
        );
        Ok(())
    }
}
