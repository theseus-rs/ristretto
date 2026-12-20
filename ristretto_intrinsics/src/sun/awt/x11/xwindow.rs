use crate::sun::awt::display_state::{AwtDisplayState, VIRTUAL_ROOT_WINDOW, write_x11_int};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XWindow.getAWTKeyCodeForKeySym(I)I", Any)]
pub fn get_awtkey_code_for_key_sym<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keysym = parameters.pop_int()?;
    let vk = match keysym {
        0xFF08 => 0x08,                              // BackSpace
        0xFF09 => 0x09,                              // Tab
        0xFF0D => 0x0A,                              // Return
        0xFF1B => 0x1B,                              // Escape
        0xFFFF => 0x7F,                              // Delete
        0xFF50 => 0x24,                              // Home
        0xFF51 => 0x25,                              // Left
        0xFF52 => 0x26,                              // Up
        0xFF53 => 0x27,                              // Right
        0xFF54 => 0x28,                              // Down
        0xFF55 => 0x21,                              // PageUp
        0xFF56 => 0x22,                              // PageDown
        0xFF57 => 0x23,                              // End
        0xFF63 => 0x9B,                              // Insert
        0xFFE1 | 0xFFE2 => 0x10,                     // Shift
        0xFFE3 | 0xFFE4 => 0x11,                     // Control
        0xFFE5 => 0x14,                              // CapsLock
        0xFFE7..=0xFFEA => 0x12,                     // Alt/Meta
        0xFFBE..=0xFFC9 => 0x70 + (keysym - 0xFFBE), // F1..F12
        0x61..=0x7A => 0x41 + (keysym - 0x61),       // a..z -> VK_A..VK_Z
        0x41..=0x5A | 0x30..=0x39 | 0x20 => keysym,
        0x2C => 0x2C,
        0x2D => 0x2D,
        0x2E => 0x2E,
        0x2F => 0x2F,
        0x3B => 0x3B,
        0x3D => 0x3D,
        0x5B => 0x5B,
        0x5C => 0x5C,
        0x5D => 0x5D,
        _ => 0,
    };
    Ok(Some(Value::Int(vk)))
}

#[intrinsic_method("sun/awt/X11/XWindow.getKeySymForAWTKeyCode(I)I", Any)]
pub fn get_key_sym_for_awtkey_code<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keycode = parameters.pop_int()?;
    let ks = match keycode {
        0x08 => 0xFF08,
        0x09 => 0xFF09,
        0x0A => 0xFF0D,
        0x1B => 0xFF1B,
        0x7F => 0xFFFF,
        0x24 => 0xFF50,
        0x25 => 0xFF51,
        0x26 => 0xFF52,
        0x27 => 0xFF53,
        0x28 => 0xFF54,
        0x21 => 0xFF55,
        0x22 => 0xFF56,
        0x23 => 0xFF57,
        0x9B => 0xFF63,
        0x10 => 0xFFE1,
        0x11 => 0xFFE3,
        0x12 => 0xFFE9,
        0x14 => 0xFFE5,
        0x70..=0x7B => 0xFFBE + (keycode - 0x70),
        0x41..=0x5A => 0x61 + (keycode - 0x41),
        0x30..=0x39 | 0x20 => keycode,
        _ => 0,
    };
    Ok(Some(Value::Int(ks)))
}

#[intrinsic_method(
    "sun/awt/X11/XWindow.getNativeColor(Ljava/awt/Color;Ljava/awt/GraphicsConfiguration;)I",
    LessThanOrEqual(JAVA_11)
)]
pub fn get_native_color<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _gc_data = parameters.pop_reference()?;
    let color = parameters.pop()?;
    let rgb = if color.is_null() {
        0
    } else {
        let obj = color.as_object_ref()?;
        obj.value("argbValue")
            .or_else(|_| obj.value("value"))
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
            & 0x00FF_FFFF
    };
    Ok(Some(Value::Int(rgb)))
}

#[intrinsic_method("sun/awt/X11/XWindow.getTopWindow(JJ)J", LessThanOrEqual(JAVA_11))]
pub fn get_top_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mut win = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        let windows = state.windows.read();
        for _ in 0..32 {
            let Some(rec) = windows.get(&win) else {
                break;
            };
            if rec.parent == 0 || rec.parent == VIRTUAL_ROOT_WINDOW {
                break;
            }
            win = rec.parent;
        }
    }
    Ok(Some(Value::Long(win)))
}

#[intrinsic_method("sun/awt/X11/XWindow.getWMInsets(JJJJJJ)V", LessThanOrEqual(JAVA_11))]
pub fn get_wminsets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let right = parameters.pop_long()?;
    let bottom = parameters.pop_long()?;
    let left = parameters.pop_long()?;
    let top = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), top, 0);
    write_x11_int(vm.as_ref(), left, 0);
    write_x11_int(vm.as_ref(), bottom, 0);
    write_x11_int(vm.as_ref(), right, 0);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XWindow.getWindowBounds(JJJJJ)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn get_window_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height_ptr = parameters.pop_long()?;
    let width_ptr = parameters.pop_long()?;
    let y_ptr = parameters.pop_long()?;
    let x_ptr = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let vm = thread.vm()?;
    let (x, y, w, h) = AwtDisplayState::try_for_vm(vm.as_ref())
        .and_then(|s| s.window_geometry(vm.as_ref(), window))
        .map_or((0, 0, 800, 600), |g| {
            (g.x, g.y, g.width.cast_signed(), g.height.cast_signed())
        });
    write_x11_int(vm.as_ref(), x_ptr, x);
    write_x11_int(vm.as_ref(), y_ptr, y);
    write_x11_int(vm.as_ref(), width_ptr, w);
    write_x11_int(vm.as_ref(), height_ptr, h);
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XWindow.haveCurrentX11InputMethodInstance()Z", Any)]
pub fn have_current_x11_input_method_instance<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XWindow.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XWindow.x11inputMethodLookupString(J[J)Z", Any)]
pub fn x11input_method_lookup_string<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keysym_array = parameters.pop_reference()?;
    let _event = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}
