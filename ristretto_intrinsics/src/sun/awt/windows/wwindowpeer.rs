use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wcomponentpeer::reshape_peer_handle;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, backend_window_for_hwnd, create_top_level_peer, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, WindowKind, WindowState};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WWindowPeer._setResizable(Z)V", Any)]
pub fn set_resizable<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let resizable = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_resizable(wid, resizable);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer._setTitle(Ljava/lang/String;)V", Any)]
pub fn set_title<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let title_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let title = if title_val.is_null() {
        String::new()
    } else {
        title_val.as_string()?
    };
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
            if let Some(rec) = state.windows.write().get_mut(&hwnd) {
                rec.title.clone_from(&title);
            }
            if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            {
                let _ = backend.set_title(wid, &title);
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer._toFront()V", Any)]
pub fn to_front<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.to_front(wid);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WWindowPeer.createAwtWindow(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create_awt_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let _ = create_top_level_peer(
        vm.as_ref(),
        &this,
        &parent,
        Win32WidgetKind::Window,
        WindowKind::Popup,
        false,
        false,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WWindowPeer.getNativeWindowSize()Ljava/awt/Dimension;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_native_window_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&this);
    let (w, h) = if hwnd != 0
        && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(geom) = state.window_geometry(vm.as_ref(), hwnd)
    {
        (geom.width.cast_signed(), geom.height.cast_signed())
    } else {
        (0, 0)
    };
    let dim = thread
        .object("java/awt/Dimension", "II", &[Value::Int(w), Value::Int(h)])
        .await?;
    Ok(Some(dim))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getScreenImOn()I", Any)]
pub fn get_screen_im_on<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&this);
    let mut screen_idx = 0i32;
    if hwnd != 0
        && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some((sx, sy, _, _)) = state.window_screen_bounds(hwnd)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        for (i, s) in backend.screens().iter().enumerate() {
            if sx >= s.x
                && sy >= s.y
                && sx < s.x.saturating_add(s.width.cast_signed())
                && sy < s.y.saturating_add(s.height.cast_signed())
            {
                screen_idx = i32::try_from(i).unwrap_or(0);
                break;
            }
        }
    }
    Ok(Some(Value::Int(screen_idx)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysIconHeight()I", Any)]
pub fn get_sys_icon_height<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(32)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysIconWidth()I", Any)]
pub fn get_sys_icon_width<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(32)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysMinHeight()I", Any)]
pub fn get_sys_min_height<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(39)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysMinWidth()I", Any)]
pub fn get_sys_min_width<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(136)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysSmIconHeight()I", Any)]
pub fn get_sys_sm_icon_height<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(16)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.getSysSmIconWidth()I", Any)]
pub fn get_sys_sm_icon_width<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(16)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.modalDisable(Ljava/awt/Dialog;J)V", Any)]
pub fn modal_disable<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _blocker_h_wnd = parameters.pop_long()?;
    let _blocker = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.modalEnable(Ljava/awt/Dialog;)V", Any)]
pub fn modal_enable<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _blocker = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.nativeGrab()V", Any)]
pub fn native_grab<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        *win_state.grabbed_hwnd.write() = hwnd;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.nativeUngrab()V", Any)]
pub fn native_ungrab<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
        let mut g = win_state.grabbed_hwnd.write();
        if *g == hwnd || hwnd == 0 {
            *g = 0;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WWindowPeer.repositionSecurityWarning()V",
    LessThanOrEqual(JAVA_21)
)]
pub fn reposition_security_warning<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.requestWindowFocus(Z)Z", Any)]
pub fn request_window_focus<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_mouse_event_cause = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd == 0 {
        return Ok(Some(Value::from(false)));
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let focusable = win_state
        .window_focusable
        .read()
        .get(&hwnd)
        .copied()
        .unwrap_or(true);
    if !focusable {
        return Ok(Some(Value::from(false)));
    }
    *win_state.focused_window_hwnd.write() = hwnd;
    *win_state.focus_owner_hwnd.write() = hwnd;
    *state.focused_native.write() = hwnd;
    if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.focus_window(wid);
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.reshapeFrame(IIII)V", Any)]
pub fn reshape_frame<T: Thread + 'static>(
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

#[intrinsic_method("sun/awt/windows/WWindowPeer.setAlwaysOnTopNative(Z)V", Any)]
pub fn set_always_on_top_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_always_on_top(wid, value);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setFocusableWindow(Z)V", Any)]
pub fn set_focusable_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_focusable = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state
            .window_focusable
            .write()
            .insert(hwnd, is_focusable);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setFullScreenExclusiveModeState(Z)V", Any)]
pub fn set_full_screen_exclusive_mode_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fs_state = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_fullscreen.write().insert(hwnd, fs_state);
        if let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let target_state = if fs_state {
                WindowState::Fullscreen
            } else {
                WindowState::Normal
            };
            let _ = backend.set_state(wid, target_state);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setIconImagesData([III[III)V", Any)]
pub fn set_icon_images_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let smh = parameters.pop_int()?;
    let smw = parameters.pop_int()?;
    let small_icon_raster = parameters.pop()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let icon_raster = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);

    let hwnd = peer_hwnd(&this);
    if hwnd == 0 {
        return Ok(None);
    }
    let (raster, rw, rh) = if !icon_raster.is_null() && w > 0 && h > 0 {
        (icon_raster, w, h)
    } else if !small_icon_raster.is_null() && smw > 0 && smh > 0 {
        (small_icon_raster, smw, smh)
    } else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let pixels = raster.as_int_vec_ref()?;
        let uw = u32::try_from(rw).unwrap_or(0);
        let uh = u32::try_from(rh).unwrap_or(0);
        let mut rgba = Vec::with_capacity((uw as usize).saturating_mul(uh as usize) * 4);
        for &argb_i in pixels
            .iter()
            .take((uw as usize).saturating_mul(uh as usize))
        {
            let argb = argb_i.cast_unsigned();
            #[expect(clippy::cast_possible_truncation)]
            {
                rgba.push((argb >> 16) as u8);
                rgba.push((argb >> 8) as u8);
                rgba.push(argb as u8);
                rgba.push((argb >> 24) as u8);
            }
        }
        let _ = backend.set_icon(wid, uw, uh, &rgba);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setMinSize(II)V", Any)]
pub fn set_min_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let uw = u32::try_from(w.max(0)).unwrap_or(0);
        let uh = u32::try_from(h.max(0)).unwrap_or(0);
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_min_sizes.write().insert(hwnd, (uw, uh));
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let min = (uw > 0 || uh > 0).then_some((uw, uh));
            let _ = backend.set_min_max_size(wid, min, None);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setOpacity(I)V", Any)]
pub fn set_opacity<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let i_opacity = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let opacity = (f32::from(u8::try_from(i_opacity.clamp(0, 255)).unwrap_or(255))) / 255.0;
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_opacity.write().insert(hwnd, opacity);
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_opacity(wid, opacity);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.setOpaqueImpl(Z)V", Any)]
pub fn set_opaque_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_opaque = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_opaque.write().insert(hwnd, is_opaque);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.toBack()V", Any)]
pub fn to_back<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.to_back(wid);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.updateInsets(Ljava/awt/Insets;)V", Any)]
pub fn update_insets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let insets = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if !insets.is_null() {
        let vm = thread.vm()?;
        let hwnd = peer_hwnd(&this);
        let (top, left, bottom, right) = if hwnd != 0
            && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(geom) = state.window_geometry(vm.as_ref(), hwnd)
        {
            (
                geom.inset_top,
                geom.inset_left,
                geom.inset_bottom,
                geom.inset_right,
            )
        } else {
            (0, 0, 0, 0)
        };
        let mut obj = insets.as_object_mut()?;
        let _ = obj.set_value("top", Value::Int(top));
        let _ = obj.set_value("left", Value::Int(left));
        let _ = obj.set_value("bottom", Value::Int(bottom));
        let _ = obj.set_value("right", Value::Int(right));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WWindowPeer.updateWindowImpl([III)V", Any)]
pub fn update_window_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let data = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);

    let hwnd = peer_hwnd(&this);
    if hwnd == 0 || data.is_null() || width <= 0 || height <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let src = data.as_int_vec_ref()?;
        let sw = usize::try_from(width).unwrap_or(0);
        let sh = usize::try_from(height).unwrap_or(0);
        backend.with_surface_mut(wid, &mut |dst, bw, bh| {
            let cw = sw.min(bw as usize);
            let ch = sh.min(bh as usize);
            for row in 0..ch {
                for col in 0..cw {
                    if let (Some(&px), Some(slot)) = (
                        src.get(row * sw + col),
                        dst.get_mut(row * (bw as usize) + col),
                    ) {
                        *slot = px.cast_unsigned();
                    }
                }
            }
        });
        backend.mark_dirty(wid, None);
        backend.flush(Some(wid));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wwindowpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_resizable(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            set_title(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(to_front(thread.clone(), Parameters::default())?, None);
        assert_eq!(to_back(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            create_awt_window(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert!(
            get_native_window_size(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(
            get_screen_im_on(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_sys_icon_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(32))
        );
        assert_eq!(
            get_sys_icon_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(32))
        );
        assert_eq!(
            get_sys_min_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(39))
        );
        assert_eq!(
            get_sys_min_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(136))
        );
        assert_eq!(
            get_sys_sm_icon_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(16))
        );
        assert_eq!(
            get_sys_sm_icon_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(16))
        );
        assert_eq!(
            modal_disable(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            modal_enable(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(native_grab(thread.clone(), Parameters::default())?, None);
        assert_eq!(native_ungrab(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            reposition_security_warning(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            request_window_focus(thread.clone(), Parameters::new(vec![Value::from(false)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            reshape_frame(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(200),
                    Value::Int(150),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_always_on_top_native(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            set_focusable_window(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            set_full_screen_exclusive_mode_state(
                thread.clone(),
                Parameters::new(vec![Value::from(false)]),
            )?,
            None
        );
        assert_eq!(
            set_icon_images_data(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_min_size(
                thread.clone(),
                Parameters::new(vec![Value::Int(100), Value::Int(100)]),
            )?,
            None
        );
        assert_eq!(
            set_opacity(thread.clone(), Parameters::new(vec![Value::Int(255)]))?,
            None
        );
        assert_eq!(
            set_opaque_impl(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            update_insets(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            update_window_impl(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        Ok(())
    }
}
