use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Modifiers, MouseButton, Parameters, Rect, Result, Thread};
use std::sync::Arc;

fn button_from_state(buttons_state: i32) -> MouseButton {
    if (buttons_state & (1 << 10)) != 0 || (buttons_state & 16) != 0 || (buttons_state & 1) != 0 {
        MouseButton::Left
    } else if (buttons_state & (1 << 12)) != 0
        || (buttons_state & 4) != 0
        || (buttons_state & 2) != 0
    {
        MouseButton::Right
    } else if (buttons_state & (1 << 11)) != 0 || (buttons_state & 8) != 0 {
        MouseButton::Middle
    } else {
        MouseButton::Left
    }
}

fn vk_to_char(vk: i32) -> Option<char> {
    match vk {
        0x0A => Some('\n'),
        0x09 => Some('\t'),
        0x08 => Some('\x08'),
        0x1B => Some('\x1B'),
        0x20 => Some(' '),
        0x30..=0x39 => u8::try_from(vk).ok().map(char::from),
        0x41..=0x5A => u8::try_from(vk + 32).ok().map(char::from),
        _ => None,
    }
}

fn mouse_event_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    x: i32,
    y: i32,
    buttons_state: i32,
    is_buttons_down_state: bool,
    is_mouse_move: bool,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(None);
    };
    let _ = backend.set_pointer_position(x, y);
    let Some(win) = backend
        .focused_window()
        .or_else(|| backend.window_list().last().copied())
    else {
        return Ok(None);
    };
    let (rx, ry) = backend
        .geometry(win)
        .map_or((x, y), |g| (x.saturating_sub(g.x), y.saturating_sub(g.y)));
    let mods = backend.modifier_state();
    if is_mouse_move {
        backend.push_event(DisplayEvent::MouseMoved {
            window: win,
            x: rx,
            y: ry,
            screen_x: x,
            screen_y: y,
            modifiers: mods,
            timestamp_ms: 0,
        });
    } else {
        let btn = button_from_state(buttons_state);
        if is_buttons_down_state {
            backend.push_event(DisplayEvent::MousePressed {
                window: win,
                x: rx,
                y: ry,
                screen_x: x,
                screen_y: y,
                button: btn,
                click_count: 1,
                modifiers: mods | btn.to_modifier_bit(),
                timestamp_ms: 0,
            });
        } else {
            backend.push_event(DisplayEvent::MouseReleased {
                window: win,
                x: rx,
                y: ry,
                screen_x: x,
                screen_y: y,
                button: btn,
                click_count: 1,
                modifiers: Modifiers::empty(),
                timestamp_ms: 0,
            });
        }
    }
    Ok(None)
}

fn capture_pixels_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    pixels: &Value,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if pixels.is_null() || width <= 0 || height <= 0 {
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
    let mut dst = pixels.as_int_vec_mut()?;
    for (slot, &px) in dst.iter_mut().zip(captured.iter()) {
        *slot = px.cast_signed();
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CRobot.initRobot()V", Any)]
pub fn init_robot<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = MacOsAwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CRobot.keyEvent(IZ)V", Any)]
pub fn key_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keydown = parameters.pop_bool()?;
    let java_key_code = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend
            .focused_window()
            .or_else(|| backend.window_list().last().copied())
    {
        let mods = backend.modifier_state();
        let ch = vk_to_char(java_key_code);
        if keydown {
            backend.push_event(DisplayEvent::KeyPressed {
                window: win,
                key_code: java_key_code,
                key_location: 1,
                key_char: ch,
                raw_code: 0,
                modifiers: mods,
                timestamp_ms: 0,
            });
        } else {
            backend.push_event(DisplayEvent::KeyReleased {
                window: win,
                key_code: java_key_code,
                key_location: 1,
                key_char: ch,
                raw_code: 0,
                modifiers: mods,
                timestamp_ms: 0,
            });
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CRobot.mouseEvent(IIIIZZ)V", LessThanOrEqual(JAVA_8))]
pub fn mouse_event_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_mouse_move = parameters.pop_bool()?;
    let is_buttons_down_state = parameters.pop_bool()?;
    let buttons_state = parameters.pop_int()?;
    let last_y = parameters.pop_int()?;
    let last_x = parameters.pop_int()?;
    let _display_id = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    mouse_event_impl(
        &thread,
        last_x,
        last_y,
        buttons_state,
        is_buttons_down_state,
        is_mouse_move,
    )
}

#[intrinsic_method("sun/lwawt/macosx/CRobot.mouseEvent(IIIZZ)V", GreaterThan(JAVA_8))]
pub fn mouse_event_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_mouse_move = parameters.pop_bool()?;
    let is_buttons_down_state = parameters.pop_bool()?;
    let buttons_state = parameters.pop_int()?;
    let last_y = parameters.pop_int()?;
    let last_x = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    mouse_event_impl(
        &thread,
        last_x,
        last_y,
        buttons_state,
        is_buttons_down_state,
        is_mouse_move,
    )
}

#[intrinsic_method("sun/lwawt/macosx/CRobot.mouseWheel(I)V", Any)]
pub fn mouse_wheel<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wheel_amt = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend
            .focused_window()
            .or_else(|| backend.window_list().last().copied())
    {
        let (sx, sy) = backend.pointer_position();
        let (rx, ry) = backend.geometry(win).map_or((sx, sy), |g| {
            (sx.saturating_sub(g.x), sy.saturating_sub(g.y))
        });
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
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CRobot.nativeGetScreenPixels(IIII[I)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_get_screen_pixels_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixels = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    capture_pixels_impl(&thread, x, y, width, height, &pixels)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CRobot.nativeGetScreenPixels(IIIID[I)V",
    GreaterThan(JAVA_8)
)]
pub fn native_get_screen_pixels_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixels = parameters.pop()?;
    let _scale = parameters.pop_double()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    capture_pixels_impl(&thread, x, y, width, height, &pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_crobot_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_robot(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            key_event(
                thread.clone(),
                Parameters::new(vec![Value::Int(65), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            mouse_event_1(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(16),
                    Value::from(true),
                    Value::from(true),
                ]),
            )?,
            None
        );
        assert_eq!(
            mouse_wheel(thread.clone(), Parameters::new(vec![Value::Int(1)]))?,
            None
        );
        assert_eq!(
            native_get_screen_pixels_1(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Double(1.0),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_crobot_java8_methods() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(
            mouse_event_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(1),
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(16),
                    Value::from(true),
                    Value::from(true),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_get_screen_pixels_0(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
