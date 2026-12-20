use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, backend_window_for_hwnd, create_top_level_peer,
    paint_menubar_for_frame, peer_hwnd, peer_pdata, target_bool_field,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DisplayEvent, Parameters, Result, Thread, WindowKind, WindowState};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WFramePeer.clearMaximizedBounds()V", Any)]
pub fn clear_maximized_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
            win_state.window_max_bounds.write().remove(&hwnd);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WFramePeer.createAwtFrame(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create_awt_frame<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let undecorated = target_bool_field(&this, "undecorated", false);
    let _ = create_top_level_peer(
        vm.as_ref(),
        &this,
        &parent,
        Win32WidgetKind::Frame,
        WindowKind::Normal,
        !undecorated,
        false,
    )?;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFramePeer.getState()I", Any)]
pub fn get_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    let bits = if hwnd != 0
        && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
    {
        win_state
            .window_states
            .read()
            .get(&hwnd)
            .copied()
            .unwrap_or(0)
    } else {
        0
    };
    Ok(Some(Value::Int(bits)))
}

#[intrinsic_method("sun/awt/windows/WFramePeer.getSysMenuHeight()I", Any)]
pub fn get_sys_menu_height<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(20)))
}

#[intrinsic_method("sun/awt/windows/WFramePeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFramePeer.pSetIMMOption(Ljava/lang/String;)V", Any)]
pub fn p_set_immoption<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _option = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFramePeer.setMaximizedBounds(IIII)V", Any)]
pub fn set_maximized_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state
            .window_max_bounds
            .write()
            .insert(hwnd, (x, y, width, height));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WFramePeer.setMenuBar0(Lsun/awt/windows/WMenuBarPeer;)V",
    Any
)]
pub fn set_menu_bar0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mb_peer = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        let mb_id = peer_pdata(&mb_peer);
        if mb_id != 0 {
            win_state.window_menubar.write().insert(hwnd, mb_id);
        } else {
            win_state.window_menubar.write().remove(&hwnd);
        }
        paint_menubar_for_frame(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFramePeer.setState(I)V", Any)]
pub fn set_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let state_bits = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.window_states.write().insert(hwnd, state_bits);
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let ws = if (state_bits & 1) != 0 {
                WindowState::Iconified
            } else if (state_bits & 6) == 6 {
                WindowState::MaximizedBoth
            } else if (state_bits & 2) != 0 {
                WindowState::MaximizedHoriz
            } else if (state_bits & 4) != 0 {
                WindowState::MaximizedVert
            } else {
                WindowState::Normal
            };
            let _ = backend.set_state(wid, ws);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFramePeer.synthesizeWmActivate(Z)V", Any)]
pub fn synthesize_wm_activate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let do_activate = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            backend.push_event(DisplayEvent::WindowFocused {
                window: wid,
                focused: do_activate,
            });
            backend.wakeup();
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wframepeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            clear_maximized_bounds(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            create_awt_frame(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_state(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_sys_menu_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(20))
        );
        assert_eq!(
            p_set_immoption(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_maximized_bounds(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(800),
                    Value::Int(600),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_menu_bar0(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_state(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            synthesize_wm_activate(thread, Parameters::new(vec![Value::from(true)]))?,
            None
        );
        Ok(())
    }
}
