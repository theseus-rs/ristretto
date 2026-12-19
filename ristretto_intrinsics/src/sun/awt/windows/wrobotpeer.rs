use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, Equal};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Modifiers, MouseButton, Parameters, Rect, Result, Thread};
use std::sync::Arc;

const fn button_from_mask(mask: i32) -> MouseButton {
    if (mask & (1 << 10)) != 0 || (mask & 16) != 0 {
        MouseButton::Left
    } else if (mask & (1 << 11)) != 0 || (mask & 8) != 0 {
        MouseButton::Middle
    } else if (mask & (1 << 12)) != 0 || (mask & 4) != 0 {
        MouseButton::Right
    } else {
        MouseButton::Left
    }
}

#[intrinsic_method("sun/awt/windows/WRobotPeer._dispose()V", Equal(JAVA_8))]
pub fn dispose<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.create()V", Equal(JAVA_8))]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.getRGBPixels(IIII[I)V", Any)]
pub fn get_rgbpixels<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixel_array = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if pixel_array.is_null() || width <= 0 || height <= 0 {
        return Ok(None);
    }
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(None);
    };
    let rect = Rect::new(
        x,
        y,
        u32::try_from(width).unwrap_or(0),
        u32::try_from(height).unwrap_or(0),
    );
    let captured = backend.capture_screen(rect)?;
    let mut dst = pixel_array.as_int_vec_mut()?;
    for (slot, &px) in dst.iter_mut().zip(captured.iter()) {
        *slot = px.cast_signed();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.keyPress(I)V", Any)]
pub fn key_press<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let javakey = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let mods = backend.modifier_state();
        backend.push_event(DisplayEvent::KeyPressed {
            window: win,
            key_code: javakey,
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: mods,
            timestamp_ms: 0,
        });
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.keyRelease(I)V", Any)]
pub fn key_release<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let javakey = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let mods = backend.modifier_state();
        backend.push_event(DisplayEvent::KeyReleased {
            window: win,
            key_code: javakey,
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: mods,
            timestamp_ms: 0,
        });
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.mouseMoveImpl(II)V", Any)]
pub fn mouse_move_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.set_pointer_position(x, y)?;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.mousePress(I)V", Any)]
pub fn mouse_press<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buttons = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let (sx, sy) = backend.pointer_position();
        let (rx, ry) = backend
            .geometry(win)
            .map_or((sx, sy), |g| (sx - g.x, sy - g.y));
        let btn = button_from_mask(buttons);
        let mods = backend.modifier_state() | btn.to_modifier_bit();
        backend.push_event(DisplayEvent::MousePressed {
            window: win,
            x: rx,
            y: ry,
            screen_x: sx,
            screen_y: sy,
            button: btn,
            click_count: 1,
            modifiers: mods,
            timestamp_ms: 0,
        });
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.mouseRelease(I)V", Any)]
pub fn mouse_release<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buttons = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let (sx, sy) = backend.pointer_position();
        let (rx, ry) = backend
            .geometry(win)
            .map_or((sx, sy), |g| (sx - g.x, sy - g.y));
        let btn = button_from_mask(buttons);
        backend.push_event(DisplayEvent::MouseReleased {
            window: win,
            x: rx,
            y: ry,
            screen_x: sx,
            screen_y: sy,
            button: btn,
            click_count: 1,
            modifiers: Modifiers::empty(),
            timestamp_ms: 0,
        });
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WRobotPeer.mouseWheel(I)V", Any)]
pub fn mouse_wheel<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wheel_amt = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let (sx, sy) = backend.pointer_position();
        let (rx, ry) = backend
            .geometry(win)
            .map_or((sx, sy), |g| (sx - g.x, sy - g.y));
        backend.push_event(DisplayEvent::MouseWheel {
            window: win,
            x: rx,
            y: ry,
            screen_x: sx,
            screen_y: sy,
            delta_x: 0.0,
            delta_y: f64::from(wheel_amt),
            modifiers: backend.modifier_state(),
            timestamp_ms: 0,
        });
        backend.wakeup();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wrobotpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(create(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            mouse_move_impl(
                thread.clone(),
                Parameters::new(vec![Value::Int(10), Value::Int(20)]),
            )?,
            None
        );
        assert_eq!(
            mouse_press(thread.clone(), Parameters::new(vec![Value::Int(16)]))?,
            None
        );
        assert_eq!(
            mouse_release(thread.clone(), Parameters::new(vec![Value::Int(16)]))?,
            None
        );
        assert_eq!(
            mouse_wheel(thread.clone(), Parameters::new(vec![Value::Int(1)]))?,
            None
        );
        assert_eq!(
            key_press(thread.clone(), Parameters::new(vec![Value::Int(65)]))?,
            None
        );
        assert_eq!(
            key_release(thread.clone(), Parameters::new(vec![Value::Int(65)]))?,
            None
        );
        assert_eq!(
            get_rgbpixels(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        assert_eq!(dispose(thread, Parameters::default())?, None);
        Ok(())
    }
}
