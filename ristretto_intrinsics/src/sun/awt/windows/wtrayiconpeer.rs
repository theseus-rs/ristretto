use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32TrayRecord, peer_pdata, set_peer_handles,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, TrayIconConfig};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WTrayIconPeer._displayMessage(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
    Any
)]
pub fn display_message<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _message_type = parameters.pop()?;
    let text_val = parameters.pop()?;
    let caption_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let caption = if caption_val.is_null() {
        String::new()
    } else {
        caption_val.as_string()?
    };
    let text = if text_val.is_null() {
        String::new()
    } else {
        text_val.as_string()?
    };
    let id = peer_pdata(&this);
    let vm = thread.vm()?;
    if id != 0
        && let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = ws.tray_icons.read().get(&id)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.tray_notify(rec.backend_id, &caption, &text);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTrayIconPeer._dispose()V", Any)]
pub fn dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(rec) = ws.tray_icons.write().remove(&id)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.tray_remove(rec.backend_id);
        }
        set_peer_handles(&this, 0);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTrayIconPeer.create()V", Any)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let backend_id = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend
            .tray_add(TrayIconConfig {
                id: 0,
                tooltip: String::new(),
                width: 16,
                height: 16,
                rgba: vec![0; 16 * 16 * 4],
            })
            .unwrap_or(0)
    } else {
        0
    };
    win_state.tray_icons.write().insert(
        handle,
        Win32TrayRecord {
            backend_id,
            tooltip: String::new(),
            width: 16,
            height: 16,
            rgba: Vec::new(),
        },
    );
    set_peer_handles(&this, handle);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTrayIconPeer.setNativeIcon([I[BIII)V", Any)]
pub fn set_native_icon<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let n_h = parameters.pop_int()?;
    let n_w = parameters.pop_int()?;
    let _n_ss = parameters.pop_int()?;
    let _and_mask = parameters.pop()?;
    let int_raster_data = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 && !int_raster_data.is_null() && n_w > 0 && n_h > 0 {
        let uw = u32::try_from(n_w).unwrap_or(0);
        let uh = u32::try_from(n_h).unwrap_or(0);
        let pixels = int_raster_data.as_int_vec_ref()?;
        let mut rgba = Vec::with_capacity((uw as usize).saturating_mul(uh as usize) * 4);
        for &px_i in pixels
            .iter()
            .take((uw as usize).saturating_mul(uh as usize))
        {
            let px = px_i.cast_unsigned();
            #[expect(clippy::cast_possible_truncation)]
            {
                rgba.push((px >> 16) as u8);
                rgba.push((px >> 8) as u8);
                rgba.push(px as u8);
                rgba.push((px >> 24) as u8);
            }
        }
        let vm = thread.vm()?;
        if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(rec) = ws.tray_icons.write().get_mut(&id)
        {
            rec.width = uw;
            rec.height = uh;
            rec.rgba = rgba;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTrayIconPeer.setToolTip(Ljava/lang/String;)V", Any)]
pub fn set_tool_tip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tooltip_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let tooltip = if tooltip_val.is_null() {
        String::new()
    } else {
        tooltip_val.as_string()?
    };
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
            let cfg = ws.tray_icons.write().get_mut(&id).map(|rec| {
                rec.tooltip = tooltip;
                TrayIconConfig {
                    id: rec.backend_id,
                    tooltip: rec.tooltip.clone(),
                    width: rec.width,
                    height: rec.height,
                    rgba: rec.rgba.clone(),
                }
            });
            if let Some(cfg) = cfg
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            {
                let _ = backend.tray_update(cfg);
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTrayIconPeer.updateNativeIcon(Z)V", Any)]
pub fn update_native_icon<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _do_update = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
            let cfg = ws.tray_icons.read().get(&id).map(|rec| TrayIconConfig {
                id: rec.backend_id,
                tooltip: rec.tooltip.clone(),
                width: rec.width,
                height: rec.height,
                rgba: rec.rgba.clone(),
            });
            if let Some(cfg) = cfg
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            {
                let _ = backend.tray_update(cfg);
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wtrayiconpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(create(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_tool_tip(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_native_icon(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(16),
                    Value::Int(16),
                    Value::Int(16),
                ]),
            )?,
            None
        );
        assert_eq!(
            update_native_icon(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            display_message(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        assert_eq!(dispose(thread, Parameters::default())?, None);
        Ok(())
    }
}
