use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Modifiers, MouseButton, Parameters, Rect, Result, Thread};
use std::sync::Arc;

fn capture_pixels_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    pixel_array: &Value,
) -> Result<Option<Value>> {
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

fn button_from_mask(mask: i32) -> MouseButton {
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

#[intrinsic_method(
    "sun/awt/X11/XRobotPeer.getRGBPixelsImpl(Lsun/awt/X11GraphicsConfig;IIII[I)V",
    Equal(JAVA_8)
)]
pub fn get_rgbpixels_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixel_array = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _xgc = parameters.pop()?;
    capture_pixels_impl(&thread, x, y, width, height, &pixel_array)
}

#[intrinsic_method(
    "sun/awt/X11/XRobotPeer.getRGBPixelsImpl(Lsun/awt/X11GraphicsConfig;IIII[IZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_rgbpixels_impl_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _use_scale = parameters.pop_bool()?;
    let pixel_array = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _xgc = parameters.pop()?;
    capture_pixels_impl(&thread, x, y, width, height, &pixel_array)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.keyPressImpl(I)V", Any)]
pub fn key_press_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keycode = parameters.pop_int()?;
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let mods = backend.modifier_state();
        backend.push_event(DisplayEvent::KeyPressed {
            window: win,
            key_code: keycode,
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: mods,
            timestamp_ms: 0,
        });
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.keyReleaseImpl(I)V", Any)]
pub fn key_release_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keycode = parameters.pop_int()?;
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(win) = backend.focused_window()
    {
        let mods = backend.modifier_state();
        backend.push_event(DisplayEvent::KeyReleased {
            window: win,
            key_code: keycode,
            key_location: 1,
            key_char: None,
            raw_code: 0,
            modifiers: mods,
            timestamp_ms: 0,
        });
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.loadNativeLibraries()V", Any)]
pub fn load_native_libraries<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XRobotPeer.mouseMoveImpl(Lsun/awt/X11GraphicsConfig;II)V",
    Any
)]
pub fn mouse_move_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _xgc = parameters.pop()?;
    let vm = thread.vm()?;
    crate::sandbox::check_robot(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.set_pointer_position(x, y)?;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.mousePressImpl(I)V", Any)]
pub fn mouse_press_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buttons = parameters.pop_int()?;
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
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.mouseReleaseImpl(I)V", Any)]
pub fn mouse_release_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buttons = parameters.pop_int()?;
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
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.mouseWheelImpl(I)V", Any)]
pub fn mouse_wheel_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wheel_amt = parameters.pop_int()?;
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
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XRobotPeer.setup(I[I)V", Any)]
pub fn setup<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _button_check = parameters.pop_reference()?;
    let _number_of_buttons = parameters.pop_int()?;
    Ok(None)
}
