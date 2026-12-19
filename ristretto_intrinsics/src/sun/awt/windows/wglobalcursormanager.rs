use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, backend_window_for_hwnd, peer_hwnd, peer_target,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{CursorKind, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WGlobalCursorManager.findHeavyweightUnderCursor(Z)Ljava/awt/Component;",
    Any
)]
pub fn find_heavyweight_under_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _use_cache = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let (px, py) = backend.pointer_position();
    for wid in backend.window_list().into_iter().rev() {
        if let Some(geom) = backend.geometry(wid)
            && px >= geom.x
            && py >= geom.y
            && px < geom.x.saturating_add(geom.width.cast_signed())
            && py < geom.y.saturating_add(geom.height.cast_signed())
        {
            let (hwnd, _, _) = state.hit_test_window(wid, px - geom.x, py - geom.y);
            if let Some(peer) = win_state.peers.read().get(&hwnd)
                && let Some(target) = peer_target(peer)
            {
                return Ok(Some(target));
            }
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/awt/windows/WGlobalCursorManager.getCursorPos(Ljava/awt/Point;)V",
    Any
)]
pub fn get_cursor_pos<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let point = parameters.pop()?;
    let _this = parameters.pop().ok();
    if !point.is_null() {
        let vm = thread.vm()?;
        let (x, y) = AwtDisplayState::backend(vm.as_ref()).map_or((0, 0), |b| b.pointer_position());
        let mut obj = point.as_object_mut()?;
        let _ = obj.set_value("x", Value::Int(x));
        let _ = obj.set_value("y", Value::Int(y));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WGlobalCursorManager.getLocationOnScreen(Ljava/awt/Component;)Ljava/awt/Point;",
    Any
)]
pub async fn get_location_on_screen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let component = parameters.pop()?;
    let _this = parameters.pop().ok();
    let (sx, sy) = if component.is_null() {
        (0, 0)
    } else {
        let vm = thread.vm()?;
        let peer_val = component
            .as_object_ref()
            .ok()
            .and_then(|o| o.value("peer").ok())
            .unwrap_or_else(Value::null);
        let hwnd = peer_hwnd(&peer_val);
        if hwnd != 0
            && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        {
            state
                .window_screen_bounds(hwnd)
                .map_or((0, 0), |(x, y, _, _)| (x, y))
        } else {
            (0, 0)
        }
    };
    let pt = thread
        .object("java/awt/Point", "II", &[Value::Int(sx), Value::Int(sy)])
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method(
    "sun/awt/windows/WGlobalCursorManager.setCursor(Ljava/awt/Component;Ljava/awt/Cursor;Z)V",
    Any
)]
pub fn set_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _use_cache = parameters.pop_bool()?;
    let cursor = parameters.pop()?;
    let component = parameters.pop()?;
    let _this = parameters.pop().ok();

    let kind = if !cursor.is_null()
        && let Ok(obj) = cursor.as_object_ref()
    {
        let ctype = obj
            .value("type")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        if ctype == -1 {
            let p_data = obj
                .value("pData")
                .ok()
                .and_then(|v| v.as_i64().ok())
                .unwrap_or(0);
            CursorKind::Custom(p_data.cast_unsigned())
        } else {
            CursorKind::from_awt_type(ctype)
        }
    } else {
        CursorKind::Default
    };

    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        *ws.current_cursor.write() = kind;
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let mut target_wid = None;
        if !component.is_null()
            && let Ok(obj) = component.as_object_ref()
            && let Ok(peer_val) = obj.value("peer")
        {
            let hwnd = peer_hwnd(&peer_val);
            if hwnd != 0
                && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            {
                target_wid = backend_window_for_hwnd(&state, hwnd);
            }
        }
        if let Some(wid) = target_wid.or_else(|| backend.focused_window()) {
            let _ = backend.set_cursor(wid, kind);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wglobalcursormanager_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            find_heavyweight_under_cursor(
                thread.clone(),
                Parameters::new(vec![Value::from(false)])
            )?,
            Some(Value::Object(None))
        );
        assert_eq!(
            get_cursor_pos(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert!(
            get_location_on_screen(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await?
                .is_some()
        );
        assert_eq!(
            set_cursor(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::from(false),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
