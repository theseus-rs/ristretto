use crate::sun::awt::display_state::{
    AwtDisplayState, QueuedX11Event, VIRTUAL_DISPLAY_PTR, VIRTUAL_ROOT_WINDOW, alloc_x11_zeroed,
    write_x11_i64, write_x11_int, write_x11_long,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Parameters, Rect, Result, Thread, VM};
use std::sync::Arc;
use std::time::Duration;

// X11 Event Type constants (X.h)
const KEY_PRESS: i32 = 2;
const KEY_RELEASE: i32 = 3;
const BUTTON_PRESS: i32 = 4;
const BUTTON_RELEASE: i32 = 5;
const MOTION_NOTIFY: i32 = 6;
const ENTER_NOTIFY: i32 = 7;
const LEAVE_NOTIFY: i32 = 8;
const FOCUS_IN: i32 = 9;
const FOCUS_OUT: i32 = 10;
const EXPOSE: i32 = 12;
const DESTROY_NOTIFY: i32 = 17;
const UNMAP_NOTIFY: i32 = 18;
const MAP_NOTIFY: i32 = 19;
const REPARENT_NOTIFY: i32 = 21;
const CONFIGURE_NOTIFY: i32 = 22;
const PROPERTY_NOTIFY: i32 = 28;
const SELECTION_NOTIFY: i32 = 31;
const CLIENT_MESSAGE: i32 = 33;

fn write_expose_event<V: VM + ?Sized>(vm: &V, ptr: i64, window: i64, rect: Rect) {
    write_x11_int(vm, ptr, EXPOSE);
    write_x11_i64(vm, ptr + 32, window);
    write_x11_int(vm, ptr + 40, rect.x);
    write_x11_int(vm, ptr + 44, rect.y);
    write_x11_int(vm, ptr + 48, rect.width.cast_signed());
    write_x11_int(vm, ptr + 52, rect.height.cast_signed());
    write_x11_int(vm, ptr + 56, 0); // count
}

fn write_configure_notify<V: VM + ?Sized>(
    vm: &V,
    ptr: i64,
    window: i64,
    rect: Rect,
    override_redirect: bool,
) {
    write_x11_int(vm, ptr, CONFIGURE_NOTIFY);
    write_x11_i64(vm, ptr + 32, window); // event
    write_x11_i64(vm, ptr + 40, window); // window
    write_x11_int(vm, ptr + 48, rect.x);
    write_x11_int(vm, ptr + 52, rect.y);
    write_x11_int(vm, ptr + 56, rect.width.cast_signed());
    write_x11_int(vm, ptr + 60, rect.height.cast_signed());
    if override_redirect {
        write_x11_int(vm, ptr + 80, 1);
    }
}

struct PointerHeader {
    event_type: i32,
    window: i64,
    timestamp_ms: i64,
    local_x: i32,
    local_y: i32,
    screen_x: i32,
    screen_y: i32,
}

fn write_pointer_header<V: VM + ?Sized>(vm: &V, ptr: i64, header: &PointerHeader) {
    write_x11_int(vm, ptr, header.event_type);
    write_x11_i64(vm, ptr + 32, header.window);
    write_x11_i64(vm, ptr + 40, VIRTUAL_ROOT_WINDOW);
    write_x11_i64(vm, ptr + 56, header.timestamp_ms);
    write_x11_int(vm, ptr + 64, header.local_x);
    write_x11_int(vm, ptr + 68, header.local_y);
    write_x11_int(vm, ptr + 72, header.screen_x);
    write_x11_int(vm, ptr + 76, header.screen_y);
}

fn write_window_event_header<V: VM + ?Sized>(vm: &V, ptr: i64, event_type: i32, window: i64) {
    write_x11_int(vm, ptr, event_type);
    write_x11_i64(vm, ptr + 32, window); // event
    write_x11_i64(vm, ptr + 40, window); // window
}

/// Encodes a [`QueuedX11Event`] into the 192-byte LP64 `XEvent` struct in `vm.native_memory()`
/// matching the exact field offsets verified from Corretto's `sun.awt.X11.X*Event` classes.
#[expect(clippy::too_many_lines)]
fn write_x11_event<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    event: &QueuedX11Event,
    ptr: i64,
) {
    if ptr == 0 {
        return;
    }
    let zeros = [0u8; 192];
    vm.native_memory().write_bytes(ptr, &zeros);
    let serial = state.next_serial();
    write_x11_i64(vm, ptr + 8, serial);
    write_x11_i64(vm, ptr + 24, VIRTUAL_DISPLAY_PTR);

    match event {
        QueuedX11Event::MapNotify {
            window,
            override_redirect,
        } => {
            write_window_event_header(vm, ptr, MAP_NOTIFY, *window);
            write_x11_int(vm, ptr + 48, i32::from(*override_redirect));
        }
        QueuedX11Event::UnmapNotify { window } => {
            write_window_event_header(vm, ptr, UNMAP_NOTIFY, *window);
        }
        QueuedX11Event::DestroyNotify { window } => {
            write_window_event_header(vm, ptr, DESTROY_NOTIFY, *window);
        }
        QueuedX11Event::ReparentNotify {
            window,
            parent,
            x,
            y,
        } => {
            write_window_event_header(vm, ptr, REPARENT_NOTIFY, *window);
            write_x11_i64(vm, ptr + 48, *parent);
            write_x11_int(vm, ptr + 56, *x);
            write_x11_int(vm, ptr + 60, *y);
        }
        QueuedX11Event::ConfigureNotify {
            window,
            x,
            y,
            width,
            height,
            override_redirect,
        } => {
            write_configure_notify(
                vm,
                ptr,
                *window,
                Rect::new(*x, *y, *width, *height),
                *override_redirect,
            );
        }
        QueuedX11Event::Expose {
            window,
            x,
            y,
            width,
            height,
        } => {
            write_expose_event(vm, ptr, *window, Rect::new(*x, *y, *width, *height));
        }
        QueuedX11Event::PropertyNotify {
            window,
            atom,
            state: st,
        } => {
            write_x11_int(vm, ptr, PROPERTY_NOTIFY);
            write_x11_i64(vm, ptr + 32, *window);
            write_x11_i64(vm, ptr + 40, *atom);
            write_x11_int(vm, ptr + 56, *st);
        }
        QueuedX11Event::SelectionNotify {
            requestor,
            selection,
            target,
            property,
        } => {
            write_x11_int(vm, ptr, SELECTION_NOTIFY);
            write_x11_i64(vm, ptr + 32, *requestor);
            write_x11_i64(vm, ptr + 40, *selection);
            write_x11_i64(vm, ptr + 48, *target);
            write_x11_i64(vm, ptr + 56, *property);
        }
        QueuedX11Event::ClientMessage {
            window,
            message_type,
            format,
            data,
        } => {
            write_x11_int(vm, ptr, CLIENT_MESSAGE);
            write_x11_i64(vm, ptr + 32, *window);
            write_x11_i64(vm, ptr + 40, *message_type);
            write_x11_int(vm, ptr + 48, *format);
            for (i, &val) in data.iter().enumerate() {
                write_x11_i64(vm, ptr + 56 + i64::try_from(i * 8).unwrap_or(0), val);
            }
        }
        QueuedX11Event::FocusChange { window, focused } => {
            write_x11_int(vm, ptr, if *focused { FOCUS_IN } else { FOCUS_OUT });
            write_x11_i64(vm, ptr + 32, *window);
            write_x11_int(vm, ptr + 40, 0); // NotifyNormal
            write_x11_int(vm, ptr + 44, 3); // NotifyNonlinear
        }
        QueuedX11Event::Display(de) => write_display_event_as_x11(vm, state, de, ptr),
    }
}

fn write_mouse_motion_event<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    event: &DisplayEvent,
    ptr: i64,
) {
    match event {
        DisplayEvent::MouseMoved {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        } => {
            let (win, local_x, local_y) = state.hit_test_window(*window, *x, *y);
            write_pointer_header(
                vm,
                ptr,
                &PointerHeader {
                    event_type: MOTION_NOTIFY,
                    window: win,
                    timestamp_ms: *timestamp_ms,
                    local_x,
                    local_y,
                    screen_x: *screen_x,
                    screen_y: *screen_y,
                },
            );
            let x11_mods = AwtDisplayState::modifiers_to_x11_state(*modifiers);
            write_x11_int(vm, ptr + 80, x11_mods);
            write_x11_int(vm, ptr + 88, 1);
        }
        DisplayEvent::MouseEntered {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        }
        | DisplayEvent::MouseExited {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        } => {
            let (win, local_x, local_y) = state.hit_test_window(*window, *x, *y);
            let event_type = if matches!(event, DisplayEvent::MouseEntered { .. }) {
                ENTER_NOTIFY
            } else {
                LEAVE_NOTIFY
            };
            write_pointer_header(
                vm,
                ptr,
                &PointerHeader {
                    event_type,
                    window: win,
                    timestamp_ms: *timestamp_ms,
                    local_x,
                    local_y,
                    screen_x: *screen_x,
                    screen_y: *screen_y,
                },
            );
            let x11_mods = AwtDisplayState::modifiers_to_x11_state(*modifiers);
            write_x11_int(vm, ptr + 80, 0);
            write_x11_int(vm, ptr + 84, 3);
            write_x11_int(vm, ptr + 88, 1);
            write_x11_int(vm, ptr + 92, 1);
            write_x11_int(vm, ptr + 96, x11_mods);
        }
        _ => {}
    }
}

fn write_mouse_button_event<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    event: &DisplayEvent,
    ptr: i64,
) {
    let (event_type, window, x, y, screen_x, screen_y, button, modifiers, timestamp_ms) =
        match event {
            DisplayEvent::MousePressed {
                window,
                x,
                y,
                screen_x,
                screen_y,
                button,
                modifiers,
                timestamp_ms,
                ..
            }
            | DisplayEvent::MouseReleased {
                window,
                x,
                y,
                screen_x,
                screen_y,
                button,
                modifiers,
                timestamp_ms,
                ..
            } => {
                let ty = if matches!(event, DisplayEvent::MousePressed { .. }) {
                    BUTTON_PRESS
                } else {
                    BUTTON_RELEASE
                };
                (
                    ty,
                    *window,
                    *x,
                    *y,
                    *screen_x,
                    *screen_y,
                    AwtDisplayState::button_to_x11(*button),
                    *modifiers,
                    *timestamp_ms,
                )
            }
            DisplayEvent::MouseWheel {
                window,
                x,
                y,
                screen_x,
                screen_y,
                delta_y,
                modifiers,
                timestamp_ms,
                ..
            } => (
                BUTTON_PRESS,
                *window,
                *x,
                *y,
                *screen_x,
                *screen_y,
                if *delta_y < 0.0 { 4 } else { 5 },
                *modifiers,
                *timestamp_ms,
            ),
            _ => return,
        };

    let (win, local_x, local_y) = state.hit_test_window(window, x, y);
    write_pointer_header(
        vm,
        ptr,
        &PointerHeader {
            event_type,
            window: win,
            timestamp_ms,
            local_x,
            local_y,
            screen_x,
            screen_y,
        },
    );
    let x11_mods = AwtDisplayState::modifiers_to_x11_state(modifiers);
    write_x11_int(vm, ptr + 80, x11_mods);
    write_x11_int(vm, ptr + 84, button);
    write_x11_int(vm, ptr + 88, 1);
}

fn write_display_event_as_x11<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    event: &DisplayEvent,
    ptr: i64,
) {
    match event {
        DisplayEvent::WindowExposed { window, rect } => {
            let win = state.native_handle_for_backend(*window).unwrap_or(0);
            write_expose_event(vm, ptr, win, *rect);
        }
        DisplayEvent::WindowResized {
            window,
            width,
            height,
            ..
        } => {
            let win = state.native_handle_for_backend(*window).unwrap_or(0);
            let (x, y) = state
                .windows
                .read()
                .get(&win)
                .map_or((0, 0), |r| (r.x, r.y));
            write_configure_notify(vm, ptr, win, Rect::new(x, y, *width, *height), false);
        }
        DisplayEvent::WindowMoved { window, x, y } => {
            let win = state.native_handle_for_backend(*window).unwrap_or(0);
            let (w, h) = state
                .windows
                .read()
                .get(&win)
                .map_or((800, 600), |r| (r.width, r.height));
            write_configure_notify(vm, ptr, win, Rect::new(*x, *y, w, h), false);
        }
        DisplayEvent::WindowCloseRequested { window } => {
            let win = state.native_handle_for_backend(*window).unwrap_or(0);
            let wm_protocols = state.intern_atom("WM_PROTOCOLS", false);
            let wm_delete = state.intern_atom("WM_DELETE_WINDOW", false);
            write_x11_int(vm, ptr, CLIENT_MESSAGE);
            write_x11_i64(vm, ptr + 32, win);
            write_x11_i64(vm, ptr + 40, wm_protocols);
            write_x11_int(vm, ptr + 48, 32);
            write_x11_i64(vm, ptr + 56, wm_delete);
        }
        DisplayEvent::WindowFocused { window, focused } => {
            let top = state.native_handle_for_backend(*window).unwrap_or(0);
            let target = state.focus_target_for_top(top);
            if *focused && target != 0 {
                *state.focused_native.write() = target;
            }
            write_x11_int(vm, ptr, if *focused { FOCUS_IN } else { FOCUS_OUT });
            write_x11_i64(vm, ptr + 32, target);
            write_x11_int(vm, ptr + 40, 0); // NotifyNormal
            write_x11_int(vm, ptr + 44, 3); // NotifyNonlinear
        }
        DisplayEvent::MouseMoved { .. }
        | DisplayEvent::MouseEntered { .. }
        | DisplayEvent::MouseExited { .. } => write_mouse_motion_event(vm, state, event, ptr),
        DisplayEvent::MousePressed { .. }
        | DisplayEvent::MouseReleased { .. }
        | DisplayEvent::MouseWheel { .. } => write_mouse_button_event(vm, state, event, ptr),
        DisplayEvent::KeyPressed {
            window,
            key_code,
            raw_code,
            modifiers,
            timestamp_ms,
            ..
        }
        | DisplayEvent::KeyReleased {
            window,
            key_code,
            raw_code,
            modifiers,
            timestamp_ms,
            ..
        } => {
            let win = state.keyboard_target_for_backend(*window);
            let ty = if matches!(event, DisplayEvent::KeyPressed { .. }) {
                KEY_PRESS
            } else {
                KEY_RELEASE
            };
            let kc = if *raw_code != 0 {
                raw_code.cast_signed()
            } else {
                vk_to_x11_keycode(*key_code)
            };
            write_x11_int(vm, ptr, ty);
            write_x11_i64(vm, ptr + 32, win);
            write_x11_i64(vm, ptr + 40, VIRTUAL_ROOT_WINDOW);
            write_x11_i64(vm, ptr + 56, *timestamp_ms);
            write_x11_int(
                vm,
                ptr + 80,
                AwtDisplayState::modifiers_to_x11_state(*modifiers),
            );
            write_x11_int(vm, ptr + 84, kc);
            write_x11_int(vm, ptr + 88, 1);
        }
        _ => {}
    }
}

const fn vk_to_x11_keycode(vk: i32) -> i32 {
    match vk {
        0x1B => 9,
        0x31..=0x39 => 10 + (vk - 0x31),
        0x30 => 19,
        0x2D => 20,
        0x3D => 21,
        0x08 => 22,
        0x09 => 23,
        0x51 => 24,
        0x57 => 25,
        0x45 => 26,
        0x52 => 27,
        0x54 => 28,
        0x59 => 29,
        0x55 => 30,
        0x49 => 31,
        0x4F => 32,
        0x50 => 33,
        0x5B => 34,
        0x5D => 35,
        0x0A => 36,
        0x11 => 37,
        0x41 => 38,
        0x53 => 39,
        0x44 => 40,
        0x46 => 41,
        0x47 => 42,
        0x48 => 43,
        0x4A => 44,
        0x4B => 45,
        0x4C => 46,
        0x3B => 47,
        0xDE => 48,
        0xC0 => 49,
        0x10 => 50,
        0x5C => 51,
        0x5A => 52,
        0x58 => 53,
        0x43 => 54,
        0x56 => 55,
        0x42 => 56,
        0x4E => 57,
        0x4D => 58,
        0x2C => 59,
        0x2E => 60,
        0x2F => 61,
        0x12 => 64,
        0x20 => 65,
        0x14 => 66,
        0x70..=0x79 => 67 + (vk - 0x70),
        0x7A => 95,
        0x7B => 96,
        0x24 => 110,
        0x26 => 111,
        0x21 => 112,
        0x25 => 113,
        0x27 => 114,
        0x23 => 115,
        0x28 => 116,
        0x22 => 117,
        0x9B => 118,
        0x7F => 119,
        _ => 0,
    }
}

const fn x11_keycode_to_keysym(keycode: i32, shifted: bool) -> i64 {
    let pair: Option<(u8, u8)> = match keycode {
        10 => Some((b'1', b'!')),
        11 => Some((b'2', b'@')),
        12 => Some((b'3', b'#')),
        13 => Some((b'4', b'$')),
        14 => Some((b'5', b'%')),
        15 => Some((b'6', b'^')),
        16 => Some((b'7', b'&')),
        17 => Some((b'8', b'*')),
        18 => Some((b'9', b'(')),
        19 => Some((b'0', b')')),
        20 => Some((b'-', b'_')),
        21 => Some((b'=', b'+')),
        24 => Some((b'q', b'Q')),
        25 => Some((b'w', b'W')),
        26 => Some((b'e', b'E')),
        27 => Some((b'r', b'R')),
        28 => Some((b't', b'T')),
        29 => Some((b'y', b'Y')),
        30 => Some((b'u', b'U')),
        31 => Some((b'i', b'I')),
        32 => Some((b'o', b'O')),
        33 => Some((b'p', b'P')),
        34 => Some((b'[', b'{')),
        35 => Some((b']', b'}')),
        38 => Some((b'a', b'A')),
        39 => Some((b's', b'S')),
        40 => Some((b'd', b'D')),
        41 => Some((b'f', b'F')),
        42 => Some((b'g', b'G')),
        43 => Some((b'h', b'H')),
        44 => Some((b'j', b'J')),
        45 => Some((b'k', b'K')),
        46 => Some((b'l', b'L')),
        47 => Some((b';', b':')),
        48 => Some((b'\'', b'"')),
        49 => Some((b'`', b'~')),
        51 => Some((b'\\', b'|')),
        52 => Some((b'z', b'Z')),
        53 => Some((b'x', b'X')),
        54 => Some((b'c', b'C')),
        55 => Some((b'v', b'V')),
        56 => Some((b'b', b'B')),
        57 => Some((b'n', b'N')),
        58 => Some((b'm', b'M')),
        59 => Some((b',', b'<')),
        60 => Some((b'.', b'>')),
        61 => Some((b'/', b'?')),
        _ => None,
    };
    if let Some((normal, shift)) = pair {
        return (if shifted { shift } else { normal }) as i64;
    }
    match keycode {
        9 => 0xFF1B,
        22 => 0xFF08,
        23 => 0xFF09,
        36 => 0xFF0D,
        37 => 0xFFE3,
        50 => 0xFFE1,
        64 => 0xFFE9,
        65 => 0x0020,
        66 => 0xFFE5,
        67..=76 => (0xFFBE + (keycode - 67)) as i64,
        95 => 0xFFC8,
        96 => 0xFFC9,
        110 => 0xFF50,
        111 => 0xFF52,
        112 => 0xFF55,
        113 => 0xFF51,
        114 => 0xFF53,
        115 => 0xFF57,
        116 => 0xFF54,
        117 => 0xFF56,
        118 => 0xFF63,
        119 => 0xFFFF,
        _ => 0,
    }
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.ExitSecondaryLoop()V", Any)]
pub fn exit_secondary_loop<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    *state.secondary_loop_exit.write() = true;
    state.x11_event_notify.notify_waiters();
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsKanaKeyboard(J)Z", Any)]
pub fn is_kana_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsKeypadKey(J)Z", Any)]
pub fn is_keypad_key<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keysym = parameters.pop_long()?;
    let is_kp = (0xFF80..=0xFFBD).contains(&keysym);
    Ok(Some(Value::from(is_kp)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsSunKeyboard(J)Z", Any)]
pub fn is_sun_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsXsunKPBehavior(J)Z", Any)]
pub fn is_xsun_kpbehavior<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangeActivePointerGrab(JIJJ)V", Any)]
pub fn xchange_active_pointer_grab<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _cursor = parameters.pop_long()?;
    let _event_mask = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConvertCase(JJJ)V", Any)]
pub fn xconvert_case<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let upper_ptr = parameters.pop_long()?;
    let lower_ptr = parameters.pop_long()?;
    let keysym = parameters.pop_long()?;
    let (lower, upper) = if (0x41..=0x5A).contains(&keysym) {
        (keysym + 32, keysym)
    } else if (0x61..=0x7A).contains(&keysym) {
        (keysym, keysym - 32)
    } else {
        (keysym, keysym)
    };
    let vm = thread.vm()?;
    write_x11_long(vm.as_ref(), lower_ptr, lower);
    write_x11_long(vm.as_ref(), upper_ptr, upper);
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XEventsQueued(JI)I", Any)]
pub fn xevents_queued<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _mode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        while let Some(ev) = backend.poll_event() {
            if !matches!(ev, DisplayEvent::Wakeup) {
                state.sync_record_from_display_event(&ev);
                state.push_x11_event(QueuedX11Event::Display(ev));
            }
        }
    }
    let count = i32::try_from(state.x11_events.read().len()).unwrap_or(0);
    Ok(Some(Value::Int(count)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFilterEvent(JJ)Z", Any)]
pub fn xfilter_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _event = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeModifiermap(J)V", Any)]
pub fn xfree_modifiermap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let map = parameters.pop_long()?;
    if map != 0 {
        let vm = thread.vm()?;
        if vm.native_memory().contains(map) {
            vm.native_memory().free(map);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetInputFocus(J)J", Any)]
pub fn xget_input_focus<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let focused = *state.focused_native.read();
    Ok(Some(Value::Long(focused)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetModifierMapping(J)J", Any)]
pub fn xget_modifier_mapping<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    // 8 modifier rows * 2 keycodes per mod = 16 bytes
    let keymap_buf = alloc_x11_zeroed(vm.as_ref(), 16);
    let mods: [u8; 16] = [
        50, 0, // Shift
        66, 0, // Lock (CapsLock)
        37, 0, // Control
        64, 0, // Mod1 (Alt)
        77, 0, // Mod2 (NumLock)
        0, 0, // Mod3
        133, 0, // Mod4 (Meta)
        0, 0, // Mod5
    ];
    vm.native_memory().write_bytes(keymap_buf, &mods);
    // XModifierKeymap: max_keypermod@0 (int), modifiermap@8 (ptr)
    let map = alloc_x11_zeroed(vm.as_ref(), 16);
    write_x11_int(vm.as_ref(), map, 2);
    write_x11_i64(vm.as_ref(), map + 8, keymap_buf);
    Ok(Some(Value::Long(map)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetPointerMapping(JJI)I", Any)]
pub fn xget_pointer_mapping<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nmap = parameters.pop_int()?;
    let map_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let buttons = [1u8, 2, 3, 4, 5];
    let n = usize::try_from(nmap.max(0)).unwrap_or(0).min(buttons.len());
    if map_ptr != 0
        && let Some(slice) = buttons.get(..n)
        && !slice.is_empty()
    {
        vm.native_memory().write_bytes(map_ptr, slice);
    }
    Ok(Some(Value::Int(5)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabKeyboard(JJIIIJ)I", Any)]
pub fn xgrab_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _keyboard_mode = parameters.pop_int()?;
    let _pointer_mode = parameters.pop_int()?;
    let _owner_events = parameters.pop_int()?;
    let _grab_window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(0))) // GrabSuccess
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabPointer(JJIIIIJJJ)I", Any)]
pub fn xgrab_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _cursor = parameters.pop_long()?;
    let _confine_to = parameters.pop_long()?;
    let _keyboard_mode = parameters.pop_int()?;
    let _pointer_mode = parameters.pop_int()?;
    let _event_mask = parameters.pop_int()?;
    let _owner_events = parameters.pop_int()?;
    let _grab_window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(0))) // GrabSuccess
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XKeycodeToKeysym(JII)J", Any)]
pub fn xkeycode_to_keysym<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let keycode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(x11_keycode_to_keysym(
        keycode,
        index == 1,
    ))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XKeysymToKeycode(JJ)I", Any)]
pub fn xkeysym_to_keycode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keysym = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let kc = match keysym {
        0xFF1B => 9,
        0xFF08 => 22,
        0xFF09 => 23,
        0xFF0D => 36,
        0xFFE1 | 0xFFE2 => 50,
        0xFFE3 | 0xFFE4 => 37,
        0xFFE5 => 66,
        0xFFE9 | 0xFFEA => 64,
        0x0020 => 65,
        0x61..=0x7A => vk_to_x11_keycode(0x41 + i32::try_from(keysym - 0x61).unwrap_or(0)),
        0x41..=0x5A | 0x30..=0x39 => vk_to_x11_keycode(i32::try_from(keysym).unwrap_or(0)),
        _ => 0,
    };
    Ok(Some(Value::Int(kc)))
}

fn x11_event_mask_bit(event: &QueuedX11Event) -> i64 {
    match event {
        QueuedX11Event::MapNotify { .. }
        | QueuedX11Event::UnmapNotify { .. }
        | QueuedX11Event::DestroyNotify { .. }
        | QueuedX11Event::ReparentNotify { .. }
        | QueuedX11Event::ConfigureNotify { .. } => 1 << 17, // StructureNotifyMask
        QueuedX11Event::Expose { .. } => 1 << 15, // ExposureMask
        QueuedX11Event::PropertyNotify { .. } => 1 << 22, // PropertyChangeMask
        QueuedX11Event::FocusChange { .. } => 1 << 21, // FocusChangeMask
        QueuedX11Event::SelectionNotify { .. } | QueuedX11Event::ClientMessage { .. } => 0,
        QueuedX11Event::Display(de) => match de {
            DisplayEvent::KeyPressed { .. } => 1 << 0,
            DisplayEvent::KeyReleased { .. } => 1 << 1,
            DisplayEvent::MousePressed { .. } | DisplayEvent::MouseWheel { .. } => 1 << 2,
            DisplayEvent::MouseReleased { .. } => 1 << 3,
            DisplayEvent::MouseEntered { .. } => 1 << 4,
            DisplayEvent::MouseExited { .. } => 1 << 5,
            DisplayEvent::MouseMoved { .. } => 1 << 6,
            DisplayEvent::WindowExposed { .. } => 1 << 15,
            DisplayEvent::WindowResized { .. } | DisplayEvent::WindowMoved { .. } => 1 << 17,
            DisplayEvent::WindowFocused { .. } => 1 << 21,
            _ => 0,
        },
    }
}

fn x11_event_window(state: &AwtDisplayState, event: &QueuedX11Event) -> i64 {
    match event {
        QueuedX11Event::MapNotify { window, .. }
        | QueuedX11Event::UnmapNotify { window }
        | QueuedX11Event::DestroyNotify { window }
        | QueuedX11Event::ReparentNotify { window, .. }
        | QueuedX11Event::ConfigureNotify { window, .. }
        | QueuedX11Event::Expose { window, .. }
        | QueuedX11Event::PropertyNotify { window, .. }
        | QueuedX11Event::ClientMessage { window, .. }
        | QueuedX11Event::FocusChange { window, .. } => *window,
        QueuedX11Event::SelectionNotify { requestor, .. } => *requestor,
        QueuedX11Event::Display(de) => match de {
            DisplayEvent::WindowFocused { window, .. } => {
                let top = state.native_handle_for_backend(*window).unwrap_or(0);
                state.focus_target_for_top(top)
            }
            DisplayEvent::KeyPressed { window, .. } | DisplayEvent::KeyReleased { window, .. } => {
                state.keyboard_target_for_backend(*window)
            }
            DisplayEvent::WindowResized { window, .. }
            | DisplayEvent::WindowMoved { window, .. }
            | DisplayEvent::WindowExposed { window, .. }
            | DisplayEvent::WindowCloseRequested { window }
            | DisplayEvent::WindowStateChanged { window, .. }
            | DisplayEvent::MouseMoved { window, .. }
            | DisplayEvent::MouseEntered { window, .. }
            | DisplayEvent::MouseExited { window, .. }
            | DisplayEvent::MousePressed { window, .. }
            | DisplayEvent::MouseReleased { window, .. }
            | DisplayEvent::MouseWheel { window, .. } => {
                state.native_handle_for_backend(*window).unwrap_or(0)
            }
            _ => 0,
        },
    }
}

fn take_matching_x11_event<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    window: Option<i64>,
    mask: i64,
) -> Option<QueuedX11Event> {
    if let Some(backend) = AwtDisplayState::backend(vm) {
        while let Some(ev) = backend.poll_event() {
            if !matches!(ev, DisplayEvent::Wakeup) {
                state.sync_record_from_display_event(&ev);
                state.push_x11_event(QueuedX11Event::Display(ev));
            }
        }
    }
    let mut queue = state.x11_events.write();
    let idx = queue.iter().position(|ev| {
        let mask_ok = (x11_event_mask_bit(ev) & mask) != 0;
        let win_ok = window.is_none_or(|w| x11_event_window(state, ev) == w);
        mask_ok && win_ok
    })?;
    queue.remove(idx)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMaskEvent(JJJ)V", Any)]
pub async fn xmask_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let event_ptr = parameters.pop_long()?;
    let mask = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(ev) = take_matching_x11_event(vm.as_ref(), &state, None, mask) {
        write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XNextEvent(JJ)V", Any)]
pub async fn xnext_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    loop {
        if let Some(ev) = state.poll_x11_event(vm.as_ref()) {
            write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
            return Ok(None);
        }
        let held = crate::sun::awt::x11::xtoolkit::awt_unlock_for_wait(&thread).await;
        crate::sun::awt::x11::xtoolkit::wait_for_x11_or_backend_event(
            vm.as_ref(),
            &state,
            Duration::from_millis(50),
        )
        .await;
        crate::sun::awt::x11::xtoolkit::awt_relock_after_wait(&thread, held).await;
    }
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XNextSecondaryLoopEvent(JJ)Z", Any)]
pub async fn xnext_secondary_loop_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    *state.secondary_loop_exit.write() = false;
    loop {
        if *state.secondary_loop_exit.read() {
            return Ok(Some(Value::from(false)));
        }
        if let Some(ev) = state.poll_x11_event(vm.as_ref()) {
            write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
            return Ok(Some(Value::from(true)));
        }
        let held = crate::sun::awt::x11::xtoolkit::awt_unlock_for_wait(&thread).await;
        crate::sun::awt::x11::xtoolkit::wait_for_x11_or_backend_event(
            vm.as_ref(),
            &state,
            Duration::from_millis(50),
        )
        .await;
        crate::sun::awt::x11::xtoolkit::awt_relock_after_wait(&thread, held).await;
    }
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPeekEvent(JJ)V", Any)]
pub async fn xpeek_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(ev) = state.poll_x11_event(vm.as_ref()) {
        write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
        state.x11_events.write().push_front(ev);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPutBackEvent(JJ)V", Any)]
pub fn xput_back_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryKeymap(JJ)V", Any)]
pub fn xquery_keymap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vector_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if vector_ptr != 0 {
        let vm = thread.vm()?;
        vm.native_memory().write_bytes(vector_ptr, &[0u8; 32]);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryPointer(JJJJJJJJJ)Z", Any)]
pub fn xquery_pointer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mask_ptr = parameters.pop_long()?;
    let ptr_win_y = parameters.pop_long()?;
    let ptr_win_x = parameters.pop_long()?;
    let ptr_root_y = parameters.pop_long()?;
    let ptr_root_x = parameters.pop_long()?;
    let child_ptr = parameters.pop_long()?;
    let root_ptr = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (rx, ry, mods) = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let (x, y) = backend.pointer_position();
        (x, y, backend.modifier_state())
    } else {
        *state.last_pointer.read()
    };
    let (wx, wy, _, _) = state.window_screen_bounds(window).unwrap_or((0, 0, 0, 0));
    write_x11_long(vm.as_ref(), root_ptr, VIRTUAL_ROOT_WINDOW);
    write_x11_long(vm.as_ref(), child_ptr, 0);
    write_x11_int(vm.as_ref(), ptr_root_x, rx);
    write_x11_int(vm.as_ref(), ptr_root_y, ry);
    write_x11_int(vm.as_ref(), ptr_win_x, rx - wx);
    write_x11_int(vm.as_ref(), ptr_win_y, ry - wy);
    write_x11_int(
        vm.as_ref(),
        mask_ptr,
        AwtDisplayState::modifiers_to_x11_state(mods),
    );
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRefreshKeyboardMapping(J)V", Any)]
pub fn xrefresh_keyboard_mapping<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSelectInput(JJJ)V", Any)]
pub fn xselect_input<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mask = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(rec) = state.windows.write().get_mut(&window) {
        rec.event_mask = mask;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSendEvent(JJZJJ)I", Any)]
pub fn xsend_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    let _event_mask = parameters.pop_long()?;
    let _propagate = parameters.pop_bool()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(1)))
}

fn set_input_focus_impl<V: VM + ?Sized>(vm: &V, window: i64) -> Result<()> {
    let state = AwtDisplayState::for_vm(vm)?;
    let prev = {
        let mut focused = state.focused_native.write();
        let prev = *focused;
        *focused = window;
        prev
    };
    if window != 0 && window != prev {
        if prev != 0 {
            state.push_x11_event(QueuedX11Event::FocusChange {
                window: prev,
                focused: false,
            });
        }
        state.push_x11_event(QueuedX11Event::FocusChange {
            window,
            focused: true,
        });
    }
    if let Some(wid) = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm)
    {
        let _ = backend.focus_window(wid);
    }
    Ok(())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetInputFocus(JJ)V", Any)]
pub fn xset_input_focus<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    set_input_focus_impl(vm.as_ref(), window)?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetInputFocus2(JJJ)V", Any)]
pub fn xset_input_focus2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    set_input_focus_impl(vm.as_ref(), window)?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabKeyboard(JJ)V", Any)]
pub fn xungrab_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabPointer(JJ)V", Any)]
pub fn xungrab_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XWindowEvent(JJJJ)V", Any)]
pub async fn xwindow_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let event_ptr = parameters.pop_long()?;
    let mask = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(ev) = take_matching_x11_event(vm.as_ref(), &state, Some(window), mask) {
        write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
    } else if (mask & (1 << 22)) != 0 {
        // PropertyChangeMask query (e.g. XToolkit.getCurrentServerTime): synthesize PropertyNotify
        let ev = QueuedX11Event::PropertyNotify {
            window,
            atom: state.intern_atom("XA_WM_NAME", false),
            state: 0,
        };
        write_x11_event(vm.as_ref(), &state, &ev, event_ptr);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbFreeKeyboard(JJZ)V", Any)]
pub fn xkb_free_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _free_all = parameters.pop_bool()?;
    let _which = parameters.pop_long()?;
    let _xkb = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetEffectiveGroup(J)I", Any)]
pub fn xkb_get_effective_group<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetMap(JJJ)J", Any)]
pub fn xkb_get_map<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _device_spec = parameters.pop_long()?;
    let _which = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(0x5000)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetUpdatedMap(JJJ)J", Any)]
pub fn xkb_get_updated_map<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _xkb = parameters.pop_long()?;
    let _which = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(0x5000)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbKeycodeToKeysym(JIII)J", Any)]
pub fn xkb_keycode_to_keysym<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let level = parameters.pop_int()?;
    let _group = parameters.pop_int()?;
    let keycode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Long(x11_keycode_to_keysym(
        keycode,
        level == 1,
    ))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbLibraryVersion(JJ)Z", Any)]
pub fn xkb_library_version<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let minor = parameters.pop_long()?;
    let major = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), major, 1);
    write_x11_int(vm.as_ref(), minor, 0);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbQueryExtension(JJJJJJ)Z", Any)]
pub fn xkb_query_extension<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let minor = parameters.pop_long()?;
    let major = parameters.pop_long()?;
    let error = parameters.pop_long()?;
    let event = parameters.pop_long()?;
    let opcode = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), opcode, 135);
    write_x11_int(vm.as_ref(), event, 85);
    write_x11_int(vm.as_ref(), error, 137);
    write_x11_int(vm.as_ref(), major, 1);
    write_x11_int(vm.as_ref(), minor, 0);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSelectEventDetails(JJJJJ)V", Any)]
pub fn xkb_select_event_details<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values = parameters.pop_long()?;
    let _affect = parameters.pop_long()?;
    let _event_type = parameters.pop_long()?;
    let _device_spec = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSelectEvents(JJJJ)V", Any)]
pub fn xkb_select_events<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values = parameters.pop_long()?;
    let _bits = parameters.pop_long()?;
    let _device_spec = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSetDetectableAutoRepeat(JZ)V", Any)]
pub fn xkb_set_detectable_auto_repeat<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _detectable = parameters.pop_bool()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbTranslateKeyCode(JIJJJ)Z", Any)]
pub fn xkb_translate_key_code<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let keysym_ptr = parameters.pop_long()?;
    let mods_rtrn = parameters.pop_long()?;
    let mods = parameters.pop_long()?;
    let keycode = parameters.pop_int()?;
    let _xkb = parameters.pop_long()?;
    let shifted = (mods & 1) != 0;
    let ks = x11_keycode_to_keysym(keycode, shifted);
    let vm = thread.vm()?;
    write_x11_long(vm.as_ref(), keysym_ptr, ks);
    write_x11_int(vm.as_ref(), mods_rtrn, 0);
    Ok(Some(Value::from(ks != 0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::test_support::headful_thread;
    use ristretto_types::{DisplayBackend, WindowId};

    #[test]
    fn test_vk_to_x11_keycode_all_mappings() {
        let mut non_zero = 0;
        for vk in 0..=0xFF {
            let kc = vk_to_x11_keycode(vk);
            if kc != 0 {
                non_zero += 1;
            }
        }
        assert!(non_zero > 50);
        assert_eq!(vk_to_x11_keycode(0x1B), 9);
        assert_eq!(vk_to_x11_keycode(0x41), 38);
        assert_eq!(vk_to_x11_keycode(0x999), 0);
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_xlib_input_events_queue_and_helpers() -> Result<()> {
        let (vm, thread, backend) = headful_thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let ev_ptr = alloc_x11_zeroed(vm.as_ref(), 256);
        let map_ptr = alloc_x11_zeroed(vm.as_ref(), 64);
        let win = state
            .native_handle_for_backend(WindowId(1))
            .unwrap_or(VIRTUAL_ROOT_WINDOW);

        // write_x11_event with ptr == 0 & unhandled DisplayEvent::Wakeup & FocusChanged(true)
        write_x11_event(
            vm.as_ref(),
            &state,
            &QueuedX11Event::UnmapNotify { window: win },
            0,
        );
        write_x11_event(
            vm.as_ref(),
            &state,
            &QueuedX11Event::Display(DisplayEvent::Wakeup),
            ev_ptr,
        );
        write_x11_event(
            vm.as_ref(),
            &state,
            &QueuedX11Event::Display(DisplayEvent::WindowFocused {
                window: WindowId(1),
                focused: true,
            }),
            ev_ptr,
        );

        // xevents_queued draining backend events
        backend.push_event(DisplayEvent::WindowFocused {
            window: WindowId(1),
            focused: true,
        });
        let q = xevents_queued(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Int(0)]),
        )?
        .expect("queued")
        .as_i32()?;
        assert!(q >= 1);

        // xpeek_event, xmask_event, xwindow_event (with PropertyChangeMask), xnext_event
        xpeek_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(ev_ptr)]),
        )
        .await?;
        backend.push_event(DisplayEvent::WindowFocused {
            window: WindowId(1),
            focused: false,
        });
        xmask_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(-1), Value::Long(ev_ptr)]),
        )
        .await?;
        state.x11_events.write().clear();
        // PropertyChangeMask (1 << 22) synthesizes PropertyNotify (line 1254)
        xwindow_event(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(win),
                Value::Long(1 << 22),
                Value::Long(ev_ptr),
            ]),
        )
        .await?;

        // xnext_event waking up after waiting on empty queue (lines 998-1009)
        let state_bg = Arc::clone(&state);
        let pusher = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            state_bg.push_x11_event(QueuedX11Event::UnmapNotify { window: win });
        });
        xnext_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(ev_ptr)]),
        )
        .await?;
        let _ = pusher.await;

        // xnext_secondary_loop_event waking up with event, then exiting on secondary_loop_exit (lines 1024-1038)
        let state_bg2 = Arc::clone(&state);
        let pusher2 = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            state_bg2.push_x11_event(QueuedX11Event::UnmapNotify { window: win });
        });
        let got = xnext_secondary_loop_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(ev_ptr)]),
        )
        .await?;
        assert_eq!(got, Some(Value::from(true)));
        let _ = pusher2.await;

        let thread_bg = thread.clone();
        let exit_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = exit_secondary_loop(thread_bg, Parameters::default());
        });
        let exited = xnext_secondary_loop_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(ev_ptr)]),
        )
        .await?;
        assert_eq!(exited, Some(Value::from(false)));
        let _ = exit_task.await;

        // xget_modifier_mapping + xfree_modifiermap, xget_pointer_mapping, xquery_keymap, xselect_input
        let modmap = xget_modifier_mapping(thread.clone(), Parameters::new(vec![Value::Long(0)]))?
            .expect("modmap")
            .as_i64()?;
        xfree_modifiermap(thread.clone(), Parameters::new(vec![Value::Long(modmap)]))?;
        assert_eq!(
            xget_pointer_mapping(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(map_ptr), Value::Int(5)]),
            )?,
            Some(Value::Int(5))
        );
        xquery_keymap(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(map_ptr)]),
        )?;
        xselect_input(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(win), Value::Long(0xFF)]),
        )?;

        // Headless xquery_pointer covers the else branch (line 1101)
        let (hvm, hthread) = crate::test::thread().await?;
        let hp = alloc_x11_zeroed(hvm.as_ref(), 64);
        xquery_pointer(
            hthread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(VIRTUAL_ROOT_WINDOW),
                Value::Long(hp),
                Value::Long(hp + 8),
                Value::Long(hp + 16),
                Value::Long(hp + 20),
                Value::Long(hp + 24),
                Value::Long(hp + 28),
                Value::Long(hp + 32),
            ]),
        )?;
        hvm.native_memory().free(hp);
        vm.native_memory().free(ev_ptr);
        vm.native_memory().free(map_ptr);
        Ok(())
    }
}
