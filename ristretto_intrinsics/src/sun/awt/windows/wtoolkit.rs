use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32SyntheticEvent, Win32WidgetKind, paint_child_widgets,
    paint_menubar_for_frame, paint_widget, peer_target, screen_info_for_index,
};
use portable_atomic::Ordering;
use ristretto_classfile::VersionSpecification::{Any, Equal, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    DEFAULT_SYSTEM_COLORS, DisplayEvent, JavaObject, Modifiers, MouseButton, Parameters, Result,
    Thread, WindowState,
};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EVENT_COMPONENT_MOVED: i32 = 100;
const EVENT_COMPONENT_RESIZED: i32 = 101;
const EVENT_WINDOW_CLOSING: i32 = 201;
const EVENT_WINDOW_ACTIVATED: i32 = 205;
const EVENT_WINDOW_DEACTIVATED: i32 = 206;
const EVENT_WINDOW_GAINED_FOCUS: i32 = 207;
const EVENT_WINDOW_LOST_FOCUS: i32 = 208;
const EVENT_KEY_TYPED: i32 = 400;
const EVENT_KEY_PRESSED: i32 = 401;
const EVENT_KEY_RELEASED: i32 = 402;
const EVENT_MOUSE_CLICKED: i32 = 500;
const EVENT_MOUSE_PRESSED: i32 = 501;
const EVENT_MOUSE_RELEASED: i32 = 502;
const EVENT_MOUSE_MOVED: i32 = 503;
const EVENT_MOUSE_ENTERED: i32 = 504;
const EVENT_MOUSE_EXITED: i32 = 505;
const EVENT_MOUSE_DRAGGED: i32 = 506;
const EVENT_MOUSE_WHEEL: i32 = 507;

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

const fn awt_modifiers_ex(mods: Modifiers) -> i32 {
    // Keep Java InputEvent.*_DOWN_MASK bits (bits 6..=13).
    (mods.bits() & 0x3FC0).cast_signed()
}

const fn window_state_to_frame_bits(ws: WindowState) -> i32 {
    match ws {
        WindowState::Normal | WindowState::Fullscreen => 0,
        WindowState::Iconified => 1,
        WindowState::MaximizedHoriz => 2,
        WindowState::MaximizedVert => 4,
        WindowState::MaximizedBoth => 6,
    }
}

async fn post_peer_event<T: Thread + 'static>(thread: &Arc<T>, peer: Value, event: Value) {
    let _ = thread
        .invoke(
            "sun/awt/windows/WComponentPeer",
            "postEvent(Ljava/awt/AWTEvent;)V",
            &[peer, event],
        )
        .await;
}

async fn invoke_handle_expose<T: Thread + 'static>(
    thread: &Arc<T>,
    peer: Value,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let _ = thread
        .invoke(
            "sun/awt/windows/WComponentPeer",
            "handleExpose(IIII)V",
            &[
                peer,
                Value::Int(x),
                Value::Int(y),
                Value::Int(w),
                Value::Int(h),
            ],
        )
        .await;
}

#[expect(clippy::too_many_arguments)]
async fn post_mouse_event<T: Thread + 'static>(
    thread: &Arc<T>,
    peer: &Value,
    id: i32,
    when: i64,
    mods: i32,
    x: i32,
    y: i32,
    screen_x: i32,
    screen_y: i32,
    click_count: i32,
    popup_trigger: bool,
    button: i32,
) {
    let Some(target) = peer_target(peer) else {
        return;
    };
    let Ok(ev) = thread
        .object(
            "java/awt/event/MouseEvent",
            "Ljava/awt/Component;IJIIIIIIZI",
            &[
                target,
                Value::Int(id),
                Value::Long(when),
                Value::Int(mods),
                Value::Int(x),
                Value::Int(y),
                Value::Int(screen_x),
                Value::Int(screen_y),
                Value::Int(click_count),
                Value::from(popup_trigger),
                Value::Int(button),
            ],
        )
        .await
    else {
        return;
    };
    post_peer_event(thread, peer.clone(), ev).await;
}

async fn post_window_event<T: Thread + 'static>(thread: &Arc<T>, peer: &Value, id: i32) {
    let Some(target) = peer_target(peer) else {
        return;
    };
    let Ok(ev) = thread
        .object(
            "java/awt/event/WindowEvent",
            "Ljava/awt/Window;I",
            &[target, Value::Int(id)],
        )
        .await
    else {
        return;
    };
    post_peer_event(thread, peer.clone(), ev).await;
}

async fn post_component_event<T: Thread + 'static>(thread: &Arc<T>, peer: &Value, id: i32) {
    let Some(target) = peer_target(peer) else {
        return;
    };
    let Ok(ev) = thread
        .object(
            "java/awt/event/ComponentEvent",
            "Ljava/awt/Component;I",
            &[target, Value::Int(id)],
        )
        .await
    else {
        return;
    };
    post_peer_event(thread, peer.clone(), ev).await;
}

#[expect(clippy::too_many_lines)]
async fn dispatch_display_event<T: Thread + 'static>(
    thread: &Arc<T>,
    state: &Arc<AwtDisplayState>,
    win_state: &Arc<Win32AwtState>,
    event: DisplayEvent,
) {
    state.sync_record_from_display_event(&event);
    let Ok(vm) = thread.vm() else {
        return;
    };

    match event {
        DisplayEvent::WindowExposed { window, rect } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            paint_menubar_for_frame(vm.as_ref(), top_hwnd);
            paint_child_widgets(vm.as_ref(), top_hwnd);
            let peer = win_state.peers.read().get(&top_hwnd).cloned();
            if let Some(peer) = peer {
                invoke_handle_expose(
                    thread,
                    peer,
                    rect.x,
                    rect.y,
                    rect.width.cast_signed(),
                    rect.height.cast_signed(),
                )
                .await;
            }
            let descendants: Vec<(i64, i32, i32)> = {
                let windows = state.windows.read();
                let mut stack = vec![top_hwnd];
                let mut out = Vec::new();
                while let Some(cur) = stack.pop() {
                    if let Some(rec) = windows.get(&cur) {
                        for &c in &rec.children {
                            if let Some(crec) = windows.get(&c)
                                && crec.mapped
                            {
                                out.push((c, crec.width.cast_signed(), crec.height.cast_signed()));
                                stack.push(c);
                            }
                        }
                    }
                }
                out
            };
            for (ch, cw, ch_h) in descendants {
                let cpeer = win_state.peers.read().get(&ch).cloned();
                if let Some(cpeer) = cpeer {
                    invoke_handle_expose(thread, cpeer, 0, 0, cw, ch_h).await;
                }
            }
        }
        DisplayEvent::WindowResized {
            window,
            width,
            height,
            ..
        } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            let peer = win_state.peers.read().get(&top_hwnd).cloned();
            if let Some(peer) = peer {
                if let Some(target) = peer_target(&peer)
                    && let Ok(mut tobj) = target.as_object_mut()
                {
                    let _ = tobj.set_value("width", Value::Int(width.cast_signed()));
                    let _ = tobj.set_value("height", Value::Int(height.cast_signed()));
                }
                post_component_event(thread, &peer, EVENT_COMPONENT_RESIZED).await;
                paint_menubar_for_frame(vm.as_ref(), top_hwnd);
                paint_child_widgets(vm.as_ref(), top_hwnd);
                invoke_handle_expose(
                    thread,
                    peer,
                    0,
                    0,
                    width.cast_signed(),
                    height.cast_signed(),
                )
                .await;
            }
        }
        DisplayEvent::WindowMoved { window, x, y } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            let peer = win_state.peers.read().get(&top_hwnd).cloned();
            if let Some(peer) = peer {
                if let Some(target) = peer_target(&peer)
                    && let Ok(mut tobj) = target.as_object_mut()
                {
                    let _ = tobj.set_value("x", Value::Int(x));
                    let _ = tobj.set_value("y", Value::Int(y));
                }
                post_component_event(thread, &peer, EVENT_COMPONENT_MOVED).await;
            }
        }
        DisplayEvent::WindowCloseRequested { window } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            let peer = win_state.peers.read().get(&top_hwnd).cloned();
            if let Some(peer) = peer {
                post_window_event(thread, &peer, EVENT_WINDOW_CLOSING).await;
            }
        }
        DisplayEvent::WindowFocused { window, focused } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            if focused {
                *win_state.focused_window_hwnd.write() = top_hwnd;
                if *win_state.focus_owner_hwnd.read() == 0 {
                    *win_state.focus_owner_hwnd.write() = top_hwnd;
                }
            } else {
                if *win_state.focused_window_hwnd.read() == top_hwnd {
                    *win_state.focused_window_hwnd.write() = 0;
                }
                if *win_state.focus_owner_hwnd.read() == top_hwnd {
                    *win_state.focus_owner_hwnd.write() = 0;
                }
            }
            let peer = win_state.peers.read().get(&top_hwnd).cloned();
            if let Some(peer) = peer {
                if focused {
                    post_window_event(thread, &peer, EVENT_WINDOW_ACTIVATED).await;
                    post_window_event(thread, &peer, EVENT_WINDOW_GAINED_FOCUS).await;
                } else {
                    post_window_event(thread, &peer, EVENT_WINDOW_LOST_FOCUS).await;
                    post_window_event(thread, &peer, EVENT_WINDOW_DEACTIVATED).await;
                }
            }
        }
        DisplayEvent::WindowStateChanged {
            window,
            state: new_ws,
        } => {
            let Some(top_hwnd) = state.native_handle_for_backend(window) else {
                return;
            };
            let new_bits = window_state_to_frame_bits(new_ws);
            let old_bits = win_state
                .window_states
                .write()
                .insert(top_hwnd, new_bits)
                .unwrap_or(0);
            if old_bits != new_bits {
                let peer = win_state.peers.read().get(&top_hwnd).cloned();
                if let Some(peer) = peer {
                    let _ = thread
                        .invoke(
                            "sun/awt/windows/WWindowPeer",
                            "notifyWindowStateChanged(II)V",
                            &[peer, Value::Int(old_bits), Value::Int(new_bits)],
                        )
                        .await;
                }
            }
        }
        DisplayEvent::MouseMoved {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let dragging =
                modifiers.intersects(Modifiers::BUTTON1 | Modifiers::BUTTON2 | Modifiers::BUTTON3);
            let id = if dragging {
                EVENT_MOUSE_DRAGGED
            } else {
                EVENT_MOUSE_MOVED
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            post_mouse_event(
                thread,
                &peer,
                id,
                when,
                awt_modifiers_ex(modifiers),
                lx,
                ly,
                screen_x,
                screen_y,
                0,
                false,
                0,
            )
            .await;
        }
        DisplayEvent::MouseEntered {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            post_mouse_event(
                thread,
                &peer,
                EVENT_MOUSE_ENTERED,
                when,
                awt_modifiers_ex(modifiers),
                lx,
                ly,
                screen_x,
                screen_y,
                0,
                false,
                0,
            )
            .await;
        }
        DisplayEvent::MouseExited {
            window,
            x,
            y,
            screen_x,
            screen_y,
            modifiers,
            timestamp_ms,
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            post_mouse_event(
                thread,
                &peer,
                EVENT_MOUSE_EXITED,
                when,
                awt_modifiers_ex(modifiers),
                lx,
                ly,
                screen_x,
                screen_y,
                0,
                false,
                0,
            )
            .await;
        }
        DisplayEvent::MousePressed {
            window,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count,
            modifiers,
            timestamp_ms,
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            *win_state.last_mouse_press.write() = Some((hwnd, lx, ly));
            *win_state.focus_owner_hwnd.write() = hwnd;
            if let Some(w) = win_state.widgets.write().get_mut(&hwnd)
                && w.kind == Win32WidgetKind::Button
            {
                w.pressed = true;
            }
            paint_widget(vm.as_ref(), hwnd);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            let mods = awt_modifiers_ex(modifiers | button.to_modifier_bit());
            post_mouse_event(
                thread,
                &peer,
                EVENT_MOUSE_PRESSED,
                when,
                mods,
                lx,
                ly,
                screen_x,
                screen_y,
                i32::try_from(click_count.max(1)).unwrap_or(1),
                button == MouseButton::Right,
                button.to_awt_button(),
            )
            .await;
        }
        DisplayEvent::MouseReleased {
            window,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count,
            modifiers,
            timestamp_ms,
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            let prev_press = win_state.last_mouse_press.write().take();
            if let Some((prev_hwnd, _, _)) = prev_press {
                if let Some(w) = win_state.widgets.write().get_mut(&prev_hwnd)
                    && w.pressed
                {
                    w.pressed = false;
                }
                paint_widget(vm.as_ref(), prev_hwnd);
            }
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            let mods = awt_modifiers_ex(modifiers);
            let clicks = i32::try_from(click_count.max(1)).unwrap_or(1);
            post_mouse_event(
                thread,
                &peer,
                EVENT_MOUSE_RELEASED,
                when,
                mods,
                lx,
                ly,
                screen_x,
                screen_y,
                clicks,
                button == MouseButton::Right,
                button.to_awt_button(),
            )
            .await;

            let is_click = prev_press.is_some_and(|(ph, px, py)| {
                ph == hwnd && (px - lx).abs() <= 4 && (py - ly).abs() <= 4
            });
            if is_click {
                post_mouse_event(
                    thread,
                    &peer,
                    EVENT_MOUSE_CLICKED,
                    when,
                    mods,
                    lx,
                    ly,
                    screen_x,
                    screen_y,
                    clicks,
                    false,
                    button.to_awt_button(),
                )
                .await;
                handle_widget_click(
                    thread,
                    vm.as_ref(),
                    win_state,
                    hwnd,
                    &peer,
                    ly,
                    when,
                    mods,
                    clicks,
                )
                .await;
            }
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
        } => {
            let (hwnd, lx, ly) = state.hit_test_window(window, x, y);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let Some(target) = peer_target(&peer) else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            #[expect(clippy::cast_possible_truncation)]
            let wheel_rot = delta_y.round() as i32;
            if let Ok(ev) = thread
                .object(
                    "java/awt/event/MouseWheelEvent",
                    "Ljava/awt/Component;IJIIIIIIZIIID",
                    &[
                        target,
                        Value::Int(EVENT_MOUSE_WHEEL),
                        Value::Long(when),
                        Value::Int(awt_modifiers_ex(modifiers)),
                        Value::Int(lx),
                        Value::Int(ly),
                        Value::Int(screen_x),
                        Value::Int(screen_y),
                        Value::Int(0),
                        Value::from(false),
                        Value::Int(0),
                        Value::Int(3),
                        Value::Int(wheel_rot),
                        Value::Double(delta_y),
                    ],
                )
                .await
            {
                post_peer_event(thread, peer, ev).await;
            }
        }
        DisplayEvent::KeyPressed {
            window,
            key_code,
            key_location,
            key_char,
            modifiers,
            timestamp_ms,
            ..
        } => {
            if matches!(key_code, 20 | 144 | 145 | 262) {
                let mut locks = win_state.locking_keys.write();
                let entry = locks.entry(key_code).or_insert(false);
                *entry = !*entry;
            }
            let hwnd = resolve_key_target_hwnd(state, win_state, window);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let Some(target) = peer_target(&peer) else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            let ch_val = i32::from(
                u16::try_from(u32::from(key_char.unwrap_or('\u{FFFF}'))).unwrap_or(0xFFFF),
            );
            if let Ok(ev) = thread
                .object(
                    "java/awt/event/KeyEvent",
                    "Ljava/awt/Component;IJIICI",
                    &[
                        target,
                        Value::Int(EVENT_KEY_PRESSED),
                        Value::Long(when),
                        Value::Int(awt_modifiers_ex(modifiers)),
                        Value::Int(key_code),
                        Value::Int(ch_val),
                        Value::Int(key_location.max(1)),
                    ],
                )
                .await
            {
                post_peer_event(thread, peer, ev).await;
            }
        }
        DisplayEvent::KeyReleased {
            window,
            key_code,
            key_location,
            key_char,
            modifiers,
            timestamp_ms,
            ..
        } => {
            let hwnd = resolve_key_target_hwnd(state, win_state, window);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let Some(target) = peer_target(&peer) else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            let ch_val = i32::from(
                u16::try_from(u32::from(key_char.unwrap_or('\u{FFFF}'))).unwrap_or(0xFFFF),
            );
            if let Ok(ev) = thread
                .object(
                    "java/awt/event/KeyEvent",
                    "Ljava/awt/Component;IJIICI",
                    &[
                        target,
                        Value::Int(EVENT_KEY_RELEASED),
                        Value::Long(when),
                        Value::Int(awt_modifiers_ex(modifiers)),
                        Value::Int(key_code),
                        Value::Int(ch_val),
                        Value::Int(key_location.max(1)),
                    ],
                )
                .await
            {
                post_peer_event(thread, peer, ev).await;
            }
        }
        DisplayEvent::KeyTyped {
            window,
            ch,
            modifiers,
            timestamp_ms,
        } => {
            let hwnd = resolve_key_target_hwnd(state, win_state, window);
            let Some(peer) = win_state.peers.read().get(&hwnd).cloned() else {
                return;
            };
            let Some(target) = peer_target(&peer) else {
                return;
            };
            let when = if timestamp_ms > 0 {
                timestamp_ms
            } else {
                now_millis()
            };
            let ch_val = i32::from(u16::try_from(u32::from(ch)).unwrap_or(0));
            if let Ok(ev) = thread
                .object(
                    "java/awt/event/KeyEvent",
                    "Ljava/awt/Component;IJIICI",
                    &[
                        target,
                        Value::Int(EVENT_KEY_TYPED),
                        Value::Long(when),
                        Value::Int(awt_modifiers_ex(modifiers)),
                        Value::Int(0),
                        Value::Int(ch_val),
                        Value::Int(0),
                    ],
                )
                .await
            {
                post_peer_event(thread, peer.clone(), ev).await;
            }
            let text_changed = {
                let mut widgets = win_state.widgets.write();
                if let Some(w) = widgets.get_mut(&hwnd)
                    && matches!(
                        w.kind,
                        Win32WidgetKind::TextField | Win32WidgetKind::TextArea
                    )
                    && w.editable
                    && w.enabled
                {
                    if ch == '\u{0008}' {
                        w.label.pop();
                    } else if !ch.is_control()
                        || (ch == '\n' && w.kind == Win32WidgetKind::TextArea)
                    {
                        w.label.push(ch);
                    }
                    let len = i32::try_from(w.label.chars().count()).unwrap_or(0);
                    w.sel_start = len;
                    w.sel_end = len;
                    true
                } else {
                    false
                }
            };
            if text_changed {
                paint_widget(vm.as_ref(), hwnd);
                let _ = thread
                    .invoke(
                        "sun/awt/windows/WTextComponentPeer",
                        "valueChanged()V",
                        &[peer],
                    )
                    .await;
            }
        }
        DisplayEvent::Wakeup
        | DisplayEvent::DragDropFiles { .. }
        | DisplayEvent::ClipboardChanged
        | DisplayEvent::TrayIconActivated { .. }
        | DisplayEvent::MenuAction { .. } => {}
    }
}

#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
async fn handle_widget_click<T: Thread + 'static, V: ristretto_types::VM + ?Sized>(
    thread: &Arc<T>,
    vm: &V,
    win_state: &Arc<Win32AwtState>,
    hwnd: i64,
    peer: &Value,
    ly: i32,
    when: i64,
    mods: i32,
    clicks: i32,
) {
    let kind = win_state.widgets.read().get(&hwnd).map(|w| w.kind);
    match kind {
        Some(Win32WidgetKind::Button) => {
            let _ = thread
                .invoke(
                    "sun/awt/windows/WButtonPeer",
                    "handleAction(JI)V",
                    &[peer.clone(), Value::Long(when), Value::Int(mods)],
                )
                .await;
        }
        Some(Win32WidgetKind::Checkbox) => {
            let new_checked = {
                let mut widgets = win_state.widgets.write();
                widgets.get_mut(&hwnd).map(|w| {
                    w.checked = if w.is_radio { true } else { !w.checked };
                    w.checked
                })
            };
            if let Some(checked) = new_checked {
                paint_widget(vm, hwnd);
                let _ = thread
                    .invoke(
                        "sun/awt/windows/WCheckboxPeer",
                        "handleAction(Z)V",
                        &[peer.clone(), Value::from(checked)],
                    )
                    .await;
            }
        }
        Some(Win32WidgetKind::Choice) => {
            let next_idx = {
                let mut widgets = win_state.widgets.write();
                widgets.get_mut(&hwnd).and_then(|w| {
                    if w.items.is_empty() {
                        return None;
                    }
                    let cur = w.selected.first().copied().unwrap_or(0);
                    let nxt = (cur + 1) % w.items.len();
                    w.selected = vec![nxt];
                    i32::try_from(nxt).ok()
                })
            };
            if let Some(idx) = next_idx {
                paint_widget(vm, hwnd);
                let _ = thread
                    .invoke(
                        "sun/awt/windows/WChoicePeer",
                        "handleAction(I)V",
                        &[peer.clone(), Value::Int(idx)],
                    )
                    .await;
            }
        }
        Some(Win32WidgetKind::List) => {
            let row = usize::try_from(((ly - 3).max(0)) / 15).unwrap_or(0);
            let sel_idx = {
                let mut widgets = win_state.widgets.write();
                widgets.get_mut(&hwnd).and_then(|w| {
                    if row >= w.items.len() {
                        return None;
                    }
                    if w.multiple_select {
                        if let Some(pos) = w.selected.iter().position(|&i| i == row) {
                            w.selected.remove(pos);
                        } else {
                            w.selected.push(row);
                        }
                    } else {
                        w.selected = vec![row];
                    }
                    i32::try_from(row).ok()
                })
            };
            if let Some(idx) = sel_idx {
                paint_widget(vm, hwnd);
                let _ = thread
                    .invoke(
                        "sun/awt/windows/WListPeer",
                        "handleListChanged(I)V",
                        &[peer.clone(), Value::Int(idx)],
                    )
                    .await;
                if clicks >= 2 {
                    let _ = thread
                        .invoke(
                            "sun/awt/windows/WListPeer",
                            "handleAction(IJI)V",
                            &[
                                peer.clone(),
                                Value::Int(idx),
                                Value::Long(when),
                                Value::Int(mods),
                            ],
                        )
                        .await;
                }
            }
        }
        _ => {}
    }
}

fn resolve_key_target_hwnd(
    state: &AwtDisplayState,
    win_state: &Win32AwtState,
    window: ristretto_types::WindowId,
) -> i64 {
    let focus_owner = *win_state.focus_owner_hwnd.read();
    if focus_owner != 0 && win_state.peers.read().contains_key(&focus_owner) {
        return focus_owner;
    }
    state.keyboard_target_for_backend(window)
}

async fn dispatch_synthetic_event<T: Thread + 'static>(
    thread: &Arc<T>,
    win_state: &Arc<Win32AwtState>,
    ev: Win32SyntheticEvent,
) {
    let Ok(vm) = thread.vm() else {
        return;
    };
    match ev {
        Win32SyntheticEvent::Expose {
            hwnd,
            x,
            y,
            width,
            height,
        } => {
            paint_widget(vm.as_ref(), hwnd);
            paint_menubar_for_frame(vm.as_ref(), hwnd);
            paint_child_widgets(vm.as_ref(), hwnd);
            let peer = win_state.peers.read().get(&hwnd).cloned();
            if let Some(peer) = peer {
                invoke_handle_expose(thread, peer, x, y, width, height).await;
            }
        }
        Win32SyntheticEvent::Resize {
            hwnd,
            width,
            height,
        } => {
            paint_widget(vm.as_ref(), hwnd);
            let peer = win_state.peers.read().get(&hwnd).cloned();
            if let Some(peer) = peer {
                post_component_event(thread, &peer, EVENT_COMPONENT_RESIZED).await;
                invoke_handle_expose(thread, peer, 0, 0, width, height).await;
            }
        }
        Win32SyntheticEvent::Move { hwnd } => {
            let peer = win_state.peers.read().get(&hwnd).cloned();
            if let Some(peer) = peer {
                post_component_event(thread, &peer, EVENT_COMPONENT_MOVED).await;
            }
        }
    }
}

/// Runs a cooperative secondary event loop until `state.secondary_loop_exit` or shutdown.
pub(crate) async fn run_secondary_event_loop<T: Thread + 'static>(thread: &Arc<T>) -> Result<()> {
    let vm = thread.vm()?;
    if !AwtDisplayState::is_headful(vm.as_ref()) {
        return Ok(());
    }
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    *state.secondary_loop_exit.write() = false;
    while !*state.secondary_loop_exit.read() && !win_state.is_shutdown() {
        let mut did_work = false;
        while let Some(sev) = win_state.pop_event() {
            did_work = true;
            dispatch_synthetic_event(thread, &win_state, sev).await;
        }
        if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
            while let Some(ev) = backend.poll_event() {
                did_work = true;
                if !matches!(ev, DisplayEvent::Wakeup) {
                    dispatch_display_event(thread, &state, &win_state, ev).await;
                }
                if *state.secondary_loop_exit.read() || win_state.is_shutdown() {
                    break;
                }
            }
        }
        if !did_work {
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
    }
    Ok(())
}

#[intrinsic_method("sun/awt/windows/WToolkit.beep()V", Any)]
pub fn beep<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.beep();
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WToolkit.disableCustomPalette()V",
    LessThanOrEqual(JAVA_11)
)]
pub fn disable_custom_palette<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WToolkit.embeddedDispose()Z",
    LessThanOrEqual(JAVA_21)
)]
pub fn embedded_dispose<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
        win_state.request_shutdown();
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/windows/WToolkit.embeddedEventLoopIdleProcessing()V",
    LessThanOrEqual(JAVA_21)
)]
pub fn embedded_event_loop_idle_processing<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.embeddedInit()Z", LessThanOrEqual(JAVA_21))]
pub fn embedded_init<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[intrinsic_method("sun/awt/windows/WToolkit.eventLoop()V", Any)]
pub async fn event_loop<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if !AwtDisplayState::is_headful(vm.as_ref()) {
        return Ok(None);
    }
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let _ = thread
        .invoke("sun/awt/AWTAutoShutdown", "notifyToolkitThreadFree()V", &[])
        .await;

    while !win_state.is_shutdown() {
        let mut did_work = false;
        while let Some(sev) = win_state.pop_event() {
            did_work = true;
            dispatch_synthetic_event(&thread, &win_state, sev).await;
            if win_state.is_shutdown() {
                break;
            }
        }
        if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
            while let Some(ev) = backend.poll_event() {
                did_work = true;
                if !matches!(ev, DisplayEvent::Wakeup) {
                    dispatch_display_event(&thread, &state, &win_state, ev).await;
                }
                if win_state.is_shutdown() {
                    break;
                }
            }
        }
        if !did_work {
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.getLockingKeyStateNative(I)Z", Any)]
pub fn get_locking_key_state_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let java_key = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(&locked) = ws.locking_keys.read().get(&java_key)
    {
        return Ok(Some(Value::from(locked)));
    }
    let locked = AwtDisplayState::backend(vm.as_ref()).is_some_and(|b| {
        let mods = b.modifier_state();
        match java_key {
            20 => mods.contains(Modifiers::CAPS_LOCK),
            144 => mods.contains(Modifiers::NUM_LOCK),
            145 => mods.contains(Modifiers::SCROLL_LOCK),
            _ => false,
        }
    });
    Ok(Some(Value::from(locked)))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getMaximumCursorColors()I", Any)]
pub fn get_maximum_cursor_colors<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(1 << 24)))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getNumberOfButtonsImpl()I", Any)]
pub fn get_number_of_buttons_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(5)))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getScreenHeight()I", Equal(JAVA_8))]
pub fn get_screen_height<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    Ok(Some(Value::Int(screen.height.cast_signed())))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getScreenInsets(I)Ljava/awt/Insets;", Any)]
pub async fn get_screen_insets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let s = screen_info_for_index(vm.as_ref(), screen);
    let insets = thread
        .object(
            "java/awt/Insets",
            "IIII",
            &[
                Value::Int(s.insets.top),
                Value::Int(s.insets.left),
                Value::Int(s.insets.bottom),
                Value::Int(s.insets.right),
            ],
        )
        .await?;
    Ok(Some(insets))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getScreenWidth()I", Equal(JAVA_8))]
pub fn get_screen_width<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    Ok(Some(Value::Int(screen.width.cast_signed())))
}

#[intrinsic_method("sun/awt/windows/WToolkit.getWindowsVersion()Ljava/lang/String;", Any)]
pub async fn get_windows_version<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let version = "10.0".to_object(&thread).await?;
    Ok(Some(version))
}

#[intrinsic_method("sun/awt/windows/WToolkit.hideTouchKeyboard()V", Any)]
pub fn hide_touch_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.init()Z", Any)]
pub async fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    if AwtDisplayState::is_headful(vm.as_ref()) {
        win_state.shutdown_requested.store(false, Ordering::Release);
        Ok(Some(Value::from(true)))
    } else {
        let _ = thread
            .invoke("sun/awt/AWTAutoShutdown", "notifyToolkitThreadFree()V", &[])
            .await;
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("sun/awt/windows/WToolkit.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.isDynamicLayoutSupportedNative()Z", Any)]
pub fn is_dynamic_layout_supported_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let supported = Win32AwtState::try_for_vm(vm.as_ref())
        .is_none_or(|ws| ws.dynamic_layout.load(Ordering::Acquire));
    Ok(Some(Value::from(supported)))
}

#[intrinsic_method("sun/awt/windows/WToolkit.loadSystemColors([I)V", Any)]
pub fn load_system_colors<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let colors_arr = parameters.pop()?;
    let _this = parameters.pop().ok();
    if colors_arr.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let colors =
        AwtDisplayState::backend(vm.as_ref()).map_or(DEFAULT_SYSTEM_COLORS, |b| b.system_colors());
    let mut dst = colors_arr.as_int_vec_mut()?;
    for (slot, &argb) in dst.iter_mut().zip(colors.iter()) {
        *slot = argb.cast_signed();
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WToolkit.makeColorModel()Ljava/awt/image/ColorModel;",
    Any
)]
pub async fn make_color_model<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let cm = thread
        .object(
            "java/awt/image/DirectColorModel",
            "IIII",
            &[
                Value::Int(24),
                Value::Int(0x00FF_0000),
                Value::Int(0x0000_FF00),
                Value::Int(0x0000_00FF),
            ],
        )
        .await?;
    Ok(Some(cm))
}

#[intrinsic_method("sun/awt/windows/WToolkit.nativeSync()V", Any)]
pub fn native_sync<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.postDispose()V", Any)]
pub fn post_dispose<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
        win_state.request_shutdown();
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.quitSecondaryEventLoop()V", Any)]
pub fn quit_secondary_event_loop<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        *state.secondary_loop_exit.write() = true;
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.setDynamicLayoutNative(Z)V", Any)]
pub fn set_dynamic_layout_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dynamic = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    win_state.dynamic_layout.store(dynamic, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.setExtraMouseButtonsEnabledNative(Z)V", Any)]
pub fn set_extra_mouse_buttons_enabled_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enable = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    win_state
        .extra_mouse_buttons
        .store(enable, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.setLockingKeyStateNative(IZ)V", Any)]
pub fn set_locking_key_state_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let state = parameters.pop_bool()?;
    let java_key = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    win_state.locking_keys.write().insert(java_key, state);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.showTouchKeyboard(Z)V", Any)]
pub fn show_touch_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _caused_by_touch_event = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.shutdown()V", Any)]
pub fn shutdown<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
        win_state.request_shutdown();
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.wakeup();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WToolkit.startSecondaryEventLoop()V", Any)]
pub async fn start_secondary_event_loop<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    run_secondary_event_loop(&thread).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WToolkit.startToolkitThread(Ljava/lang/Runnable;Ljava/lang/ThreadGroup;)Z",
    Any
)]
pub fn start_toolkit_thread<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _thread_group = parameters.pop_reference()?;
    let _runnable = parameters.pop_reference()?;
    // Return false so WToolkit spawns its standard Java "AWT-Windows" thread which runs init() + eventLoop().
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/windows/WToolkit.syncNativeQueue(J)Z", Any)]
pub fn sync_native_queue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _timeout = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wtoolkit_basics() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(beep(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            disable_custom_palette(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            embedded_event_loop_idle_processing(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            embedded_init(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            embedded_dispose(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        assert_eq!(
            event_loop(thread.clone(), Parameters::default()).await?,
            None
        );
        assert_eq!(
            set_locking_key_state_native(
                thread.clone(),
                Parameters::new(vec![Value::Int(20), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            get_locking_key_state_native(thread.clone(), Parameters::new(vec![Value::Int(20)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            get_maximum_cursor_colors(thread.clone(), Parameters::default())?,
            Some(Value::Int(1 << 24))
        );
        assert_eq!(
            get_number_of_buttons_impl(thread.clone(), Parameters::default())?,
            Some(Value::Int(5))
        );
        assert_eq!(
            get_screen_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(1280))
        );
        assert_eq!(
            get_screen_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(800))
        );
        assert!(
            get_screen_insets(thread.clone(), Parameters::new(vec![Value::Int(0)]))
                .await?
                .is_some()
        );
        assert!(
            get_windows_version(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(
            hide_touch_keyboard(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            show_touch_keyboard(thread.clone(), Parameters::new(vec![Value::from(false)]))?,
            None
        );
        assert_eq!(
            init(thread.clone(), Parameters::default()).await?,
            Some(Value::from(false))
        );
        assert_eq!(
            set_dynamic_layout_native(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            is_dynamic_layout_supported_native(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        assert_eq!(
            load_system_colors(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert!(
            make_color_model(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(native_sync(thread.clone(), Parameters::default())?, None);
        assert_eq!(post_dispose(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            quit_secondary_event_loop(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            start_secondary_event_loop(thread.clone(), Parameters::default()).await?,
            None
        );
        assert_eq!(
            set_extra_mouse_buttons_enabled_native(
                thread.clone(),
                Parameters::new(vec![Value::from(true)]),
            )?,
            None
        );
        assert_eq!(shutdown(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            start_toolkit_thread(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            sync_native_queue(thread, Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::from(false))
        );
        Ok(())
    }
}
