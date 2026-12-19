use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/DefaultMouseInfoPeer.fillPointWithCoords(Ljava/awt/Point;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn fill_point_with_coords<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let point = parameters.pop()?;
    let vm = thread.vm()?;
    let (x, y) = AwtDisplayState::backend(vm.as_ref()).map_or((0, 0), |b| b.pointer_position());
    if !point.is_null() {
        let mut obj = point.as_object_mut()?;
        let _ = obj.set_value("x", Value::Int(x));
        let _ = obj.set_value("y", Value::Int(y));
    }
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "sun/awt/DefaultMouseInfoPeer.isWindowUnderMouse(Ljava/awt/Window;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_window_under_mouse<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop()?;
    if window.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let vm = thread.vm()?;
    let (px, py) = AwtDisplayState::backend(vm.as_ref()).map_or((0, 0), |b| b.pointer_position());
    let obj = window.as_object_ref()?;
    let x = obj
        .value("x")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let y = obj
        .value("y")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let w = obj
        .value("width")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let h = obj
        .value("height")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let inside = px >= x && py >= y && px < x + w && py < y + h;
    Ok(Some(Value::from(inside)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_default_mouse_info_peer() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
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
