use crate::sun::awt::display_state::{AwtDisplayState, VIRTUAL_ROOT_WINDOW};
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32SyntheticEvent, backend_window_for_hwnd, paint_child_widgets,
    paint_menubar_for_frame, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Parameters, Rect, Result, Thread, VM};
use std::sync::Arc;

fn dispose_peer_handle<V: VM + ?Sized>(vm: &V, peer: &Value) {
    let hwnd = peer_hwnd(peer);
    if hwnd == 0 {
        return;
    }
    if let Some(state) = AwtDisplayState::try_for_vm(vm) {
        let removed = state.windows.write().remove(&hwnd);
        if let Some(rec) = removed {
            if let Some(parent_rec) = state.windows.write().get_mut(&rec.parent) {
                parent_rec.children.retain(|&c| c != hwnd);
            }
            if let Some(wid) = rec.backend_window {
                state.backend_to_native.write().remove(&wid);
                state.peer_windows.write().remove(&hwnd);
                if let Some(backend) = AwtDisplayState::backend(vm) {
                    let _ = backend.destroy_window(wid);
                }
            }
            if let Some(back) = rec.back_buffer {
                state.pixmaps.write().remove(&back);
            }
        }
        state.surfaces.write().retain(|_, target| {
            !matches!(
                target,
                crate::sun::awt::display_state::SurfaceTarget::Window { handle } if *handle == hwnd
            )
        });
    }
    if let Some(win_state) = Win32AwtState::try_for_vm(vm) {
        win_state.peers.write().remove(&hwnd);
        win_state.widgets.write().remove(&hwnd);
        win_state.window_states.write().remove(&hwnd);
        win_state.window_min_sizes.write().remove(&hwnd);
        win_state.window_max_bounds.write().remove(&hwnd);
        win_state.window_focusable.write().remove(&hwnd);
        win_state.window_opacity.write().remove(&hwnd);
        win_state.window_opaque.write().remove(&hwnd);
        win_state.window_fullscreen.write().remove(&hwnd);
        win_state.window_menubar.write().remove(&hwnd);
        win_state.drop_targets.write().remove(&hwnd);
        if *win_state.focused_window_hwnd.read() == hwnd {
            *win_state.focused_window_hwnd.write() = 0;
        }
        if *win_state.focus_owner_hwnd.read() == hwnd {
            *win_state.focus_owner_hwnd.write() = 0;
        }
        if *win_state.grabbed_hwnd.read() == hwnd {
            *win_state.grabbed_hwnd.write() = 0;
        }
    }
    if !peer.is_null()
        && let Ok(mut obj) = peer.as_object_mut()
    {
        let _ = obj.set_value("hwnd", Value::Long(0));
        let _ = obj.set_value("pData", Value::Long(0));
    }
}

pub(crate) fn show_peer_handle<V: VM + ?Sized>(vm: &V, peer: &Value) {
    let hwnd = peer_hwnd(peer);
    if hwnd == 0 {
        return;
    }
    let Some(state) = AwtDisplayState::try_for_vm(vm) else {
        return;
    };
    let (wid_opt, width, height) = {
        let mut windows = state.windows.write();
        if let Some(rec) = windows.get_mut(&hwnd) {
            rec.mapped = true;
            (rec.backend_window, rec.width, rec.height)
        } else {
            return;
        }
    };
    if let Some(wid) = wid_opt {
        if let Some(backend) = AwtDisplayState::backend(vm) {
            let _ = backend.set_visible(wid, true);
            backend.push_event(DisplayEvent::WindowExposed {
                window: wid,
                rect: Rect::new(0, 0, width, height),
            });
            backend.wakeup();
        }
        paint_menubar_for_frame(vm, hwnd);
        paint_child_widgets(vm, hwnd);
    } else {
        paint_widget(vm, hwnd);
        if state.is_window_viewable(hwnd)
            && let Some(win_state) = Win32AwtState::try_for_vm(vm)
        {
            win_state.push_event(Win32SyntheticEvent::Expose {
                hwnd,
                x: 0,
                y: 0,
                width: width.cast_signed(),
                height: height.cast_signed(),
            });
        }
    }
}

pub(crate) fn hide_peer_handle<V: VM + ?Sized>(vm: &V, peer: &Value) {
    let hwnd = peer_hwnd(peer);
    if hwnd == 0 {
        return;
    }
    if let Some(state) = AwtDisplayState::try_for_vm(vm) {
        let wid_opt = {
            let mut windows = state.windows.write();
            if let Some(rec) = windows.get_mut(&hwnd) {
                rec.mapped = false;
                rec.backend_window
            } else {
                None
            }
        };
        if let Some(wid) = wid_opt
            && let Some(backend) = AwtDisplayState::backend(vm)
        {
            let _ = backend.set_visible(wid, false);
        }
    }
}

pub(crate) fn reshape_peer_handle<V: VM + ?Sized>(
    vm: &V,
    peer: &Value,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let hwnd = peer_hwnd(peer);
    if hwnd == 0 {
        return;
    }
    let width = u32::try_from(w.max(1)).unwrap_or(1);
    let height = u32::try_from(h.max(1)).unwrap_or(1);
    if let Some(state) = AwtDisplayState::try_for_vm(vm) {
        let (wid_opt, mapped, resized, ancestors_mapped) = {
            let mut windows = state.windows.write();
            let (wid_opt, mapped, resized, mut cur_parent) =
                if let Some(rec) = windows.get_mut(&hwnd) {
                    let resized = rec.width != width || rec.height != height;
                    rec.x = x;
                    rec.y = y;
                    rec.width = width;
                    rec.height = height;
                    (rec.backend_window, rec.mapped, resized, rec.parent)
                } else {
                    return;
                };
            let mut ancestors_mapped = mapped;
            for _ in 0..64 {
                if !ancestors_mapped || cur_parent == 0 || cur_parent == VIRTUAL_ROOT_WINDOW {
                    break;
                }
                if let Some(prec) = windows.get(&cur_parent) {
                    ancestors_mapped &= prec.mapped;
                    cur_parent = prec.parent;
                } else {
                    ancestors_mapped = false;
                    break;
                }
            }
            (wid_opt, mapped, resized, ancestors_mapped)
        };
        if let Some(wid) = wid_opt {
            if let Some(backend) = AwtDisplayState::backend(vm) {
                let _ = backend.set_bounds(wid, x, y, width, height);
            }
            if mapped {
                paint_menubar_for_frame(vm, hwnd);
                paint_child_widgets(vm, hwnd);
            }
        } else if mapped {
            paint_widget(vm, hwnd);
            if resized
                && ancestors_mapped
                && let Some(win_state) = Win32AwtState::try_for_vm(vm)
            {
                win_state.push_event(Win32SyntheticEvent::Expose {
                    hwnd,
                    x: 0,
                    y: 0,
                    width: width.cast_signed(),
                    height: height.cast_signed(),
                });
            }
        }
    }
}

#[intrinsic_method("sun/awt/windows/WComponentPeer._dispose()V", Any)]
pub fn dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    dispose_peer_handle(vm.as_ref(), &this);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer._setBackground(I)V", Any)]
pub fn set_background<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rgb = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let argb = rgb.cast_unsigned() | 0xFF00_0000;
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(rec) = state.windows.write().get_mut(&hwnd)
        {
            rec.background = argb;
        }
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.bg_argb = argb;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer._setFont(Ljava/awt/Font;)V", Any)]
pub fn set_font<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _font = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer._setForeground(I)V", Any)]
pub fn set_foreground<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rgb = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let argb = rgb.cast_unsigned() | 0xFF00_0000;
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.fg_argb = argb;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.addNativeDropTarget()J", Any)]
pub fn add_native_drop_target<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dt_handle = win_state.next_handle();
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        win_state.drop_targets.write().insert(hwnd, dt_handle);
    }
    Ok(Some(Value::Long(dt_handle)))
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.beginValidate()V", Any)]
pub fn begin_validate<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.createPrintedPixels(IIIII)[I", Any)]
pub async fn create_printed_pixels<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _alpha = parameters.pop_int()?;
    let src_h = parameters.pop_int()?.max(0);
    let src_w = parameters.pop_int()?.max(0);
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);

    let w_u = usize::try_from(src_w).unwrap_or(0);
    let h_u = usize::try_from(src_h).unwrap_or(0);
    let mut out = vec![0xFF_FF_FF_FFu32.cast_signed(); w_u.saturating_mul(h_u)];

    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&this);
    if hwnd != 0
        && w_u > 0
        && h_u > 0
        && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some((wid, ox, oy, _, _)) = state.resolve_window_target(hwnd)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        backend.with_surface(wid, &mut |pixels, bw, bh| {
            let buf_width = bw as usize;
            let buf_height = bh as usize;
            for row in 0..h_u {
                let sy = oy
                    .saturating_add(src_y)
                    .saturating_add(i32::try_from(row).unwrap_or(0));
                if sy < 0 || usize::try_from(sy).unwrap_or(usize::MAX) >= buf_height {
                    continue;
                }
                let src_row = usize::try_from(sy).unwrap_or(0);
                for col in 0..w_u {
                    let sx = ox
                        .saturating_add(src_x)
                        .saturating_add(i32::try_from(col).unwrap_or(0));
                    if sx < 0 || usize::try_from(sx).unwrap_or(usize::MAX) >= buf_width {
                        continue;
                    }
                    let src_col = usize::try_from(sx).unwrap_or(0);
                    if let (Some(&px), Some(slot)) = (
                        pixels.get(src_row * buf_width + src_col),
                        out.get_mut(row * w_u + col),
                    ) {
                        *slot = px.cast_signed();
                    }
                }
            }
        });
    }
    let arr = Value::try_new_object_async(vm.garbage_collector(), Reference::from(out)).await?;
    Ok(Some(arr))
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.disable()V", Any)]
pub fn disable<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.enabled = false;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.enable()V", Any)]
pub fn enable<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.enabled = true;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.endValidate()V", Any)]
pub fn end_validate<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WComponentPeer.getLocationOnScreen()Ljava/awt/Point;",
    Any
)]
pub async fn get_location_on_screen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&this);
    let (sx, sy) = if hwnd != 0
        && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
    {
        if let Some(rec) = state.windows.read().get(&hwnd).cloned()
            && let Some(wid) = rec.backend_window
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            && let Some(geom) = backend.geometry(wid)
        {
            (geom.x, geom.y)
        } else {
            state
                .window_screen_bounds(hwnd)
                .map_or((0, 0), |(x, y, _, _)| (x, y))
        }
    } else {
        (0, 0)
    };
    let pt = thread
        .object("java/awt/Point", "II", &[Value::Int(sx), Value::Int(sy)])
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.hide()V", Any)]
pub fn hide<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    hide_peer_handle(vm.as_ref(), &this);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.isObscured()Z", Any)]
pub fn is_obscured<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/windows/WComponentPeer.nativeHandleEvent(Ljava/awt/AWTEvent;)V",
    Any
)]
pub fn native_handle_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.nativeHandlesWheelScrolling()Z", Any)]
pub fn native_handles_wheel_scrolling<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/windows/WComponentPeer.pSetParent(Ljava/awt/peer/ComponentPeer;)V",
    Any
)]
pub fn p_set_parent<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let new_parent_hwnd = peer_hwnd(&new_parent);
        let target_parent = if new_parent_hwnd != 0 {
            new_parent_hwnd
        } else {
            VIRTUAL_ROOT_WINDOW
        };
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
            let mut windows = state.windows.write();
            let old_parent = windows.get(&hwnd).map(|r| r.parent);
            if let Some(old_p) = old_parent
                && old_p != target_parent
            {
                if let Some(old_rec) = windows.get_mut(&old_p) {
                    old_rec.children.retain(|&c| c != hwnd);
                }
                if let Some(rec) = windows.get_mut(&hwnd) {
                    rec.parent = target_parent;
                }
                if let Some(new_rec) = windows.get_mut(&target_parent) {
                    new_rec.children.push(hwnd);
                }
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.pShow()V", Any)]
pub fn p_show<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    show_peer_handle(vm.as_ref(), &this);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.removeNativeDropTarget()V", Any)]
pub fn remove_native_drop_target<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
            win_state.drop_targets.write().remove(&hwnd);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.reshape(IIII)V", Any)]
pub fn reshape<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    reshape_peer_handle(vm.as_ref(), &this, x, y, w, h);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.reshapeNoCheck(IIII)V", Any)]
pub fn reshape_no_check<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    reshape_peer_handle(vm.as_ref(), &this, x, y, w, h);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.setFocus(Z)V", Any)]
pub fn set_focus<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let do_set_focus = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        if do_set_focus {
            *win_state.focus_owner_hwnd.write() = hwnd;
            *state.focused_native.write() = hwnd;
            if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            {
                let _ = backend.focus_window(wid);
            }
        } else if *win_state.focus_owner_hwnd.read() == hwnd {
            *win_state.focus_owner_hwnd.write() = 0;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WComponentPeer.setRectangularShape(IIIILsun/java2d/pipe/Region;)V",
    Any
)]
pub fn set_rectangular_shape<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _region = parameters.pop_reference()?;
    let _y2 = parameters.pop_int()?;
    let _x2 = parameters.pop_int()?;
    let _y1 = parameters.pop_int()?;
    let _x1 = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.setZOrder(J)V", Any)]
pub fn set_zorder<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let above = parameters.pop_long()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
            let mut windows = state.windows.write();
            if let Some(parent_id) = windows.get(&hwnd).map(|r| r.parent)
                && let Some(parent_rec) = windows.get_mut(&parent_id)
            {
                parent_rec.children.retain(|&c| c != hwnd);
                if above == 0 {
                    parent_rec.children.push(hwnd);
                } else if let Some(pos) = parent_rec.children.iter().position(|&c| c == above) {
                    parent_rec.children.insert(pos, hwnd);
                } else {
                    parent_rec.children.push(hwnd);
                }
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.start()V", Any)]
pub fn start<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WComponentPeer.updateWindow()V", Any)]
pub fn update_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        paint_widget(vm.as_ref(), hwnd);
        paint_menubar_for_frame(vm.as_ref(), hwnd);
        paint_child_widgets(vm.as_ref(), hwnd);
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
            state.mark_drawable_dirty(vm.as_ref(), hwnd, None);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wcomponentpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(dispose(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_background(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            set_font(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_foreground(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        let dt = add_native_drop_target(thread.clone(), Parameters::default())?;
        assert!(matches!(dt, Some(Value::Long(h)) if h > 0));
        assert_eq!(begin_validate(thread.clone(), Parameters::default())?, None);
        let printed = create_printed_pixels(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(2),
                Value::Int(2),
                Value::Int(255),
            ]),
        )
        .await?;
        assert!(printed.is_some());
        assert_eq!(disable(thread.clone(), Parameters::default())?, None);
        assert_eq!(enable(thread.clone(), Parameters::default())?, None);
        assert_eq!(end_validate(thread.clone(), Parameters::default())?, None);
        assert!(
            get_location_on_screen(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(hide(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            is_obscured(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            native_handle_event(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            native_handles_wheel_scrolling(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            p_set_parent(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(p_show(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            remove_native_drop_target(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            reshape(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(100),
                    Value::Int(100),
                ]),
            )?,
            None
        );
        assert_eq!(
            reshape_no_check(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(100),
                    Value::Int(100),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_focus(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            set_rectangular_shape(
                thread.clone(),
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
        assert_eq!(
            set_zorder(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );
        assert_eq!(start(thread.clone(), Parameters::default())?, None);
        assert_eq!(update_window(thread, Parameters::default())?, None);
        Ok(())
    }
}
