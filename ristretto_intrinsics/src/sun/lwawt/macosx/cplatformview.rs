use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, NsViewRecord};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPlatformView.nativeCreateView(IIIIJ)J", Any)]
pub fn native_create_view<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_layer_ptr = parameters.pop_long()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().filter(|v| !v.is_null());

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    mac.ns_views.write().insert(
        ptr,
        NsViewRecord {
            ns_window_ptr: 0,
            window_layer_ptr,
            superview_ptr: 0,
            subviews: Vec::new(),
            x,
            y,
            width: u32::try_from(width.max(0)).unwrap_or(0),
            height: u32::try_from(height.max(0)).unwrap_or(0),
            hidden: false,
            auto_resizable: true,
            tooltip: String::new(),
            platform_view: this,
        },
    );
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformView.nativeGetLocationOnScreen(J)Ljava/awt/geom/Rectangle2D;",
    Any
)]
pub async fn native_get_location_on_screen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let awt_view = parameters.pop_long()?;
    let vm = thread.vm()?;
    let (x, y, w, h) = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(vrec) = mac.ns_views.read().get(&awt_view).cloned()
    {
        if vrec.ns_window_ptr != 0
            && let Some(wrec) = mac.ns_windows.read().get(&vrec.ns_window_ptr).cloned()
        {
            if let Some(wid) = wrec.backend_window
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
                && let Some(geom) = backend.geometry(wid)
            {
                (
                    geom.x.saturating_add(vrec.x),
                    geom.y.saturating_add(vrec.y),
                    if vrec.width > 0 {
                        vrec.width
                    } else {
                        geom.width
                    },
                    if vrec.height > 0 {
                        vrec.height
                    } else {
                        geom.height
                    },
                )
            } else {
                (
                    wrec.x.saturating_add(vrec.x),
                    wrec.y.saturating_add(vrec.y),
                    if vrec.width > 0 {
                        vrec.width
                    } else {
                        wrec.width
                    },
                    if vrec.height > 0 {
                        vrec.height
                    } else {
                        wrec.height
                    },
                )
            }
        } else {
            (vrec.x, vrec.y, vrec.width, vrec.height)
        }
    } else {
        (0, 0, 0, 0)
    };
    let rect = thread
        .object(
            "java/awt/geom/Rectangle2D$Double",
            "DDDD",
            &[
                Value::Double(f64::from(x)),
                Value::Double(f64::from(y)),
                Value::Double(f64::from(w)),
                Value::Double(f64::from(h)),
            ],
        )
        .await?;
    Ok(Some(rect))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformView.nativeGetNSViewDisplayID(J)I", Any)]
pub fn native_get_ns_view_display_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _awt_view = parameters.pop_long()?;
    let vm = thread.vm()?;
    let main_id = AwtDisplayState::backend(vm.as_ref())
        .and_then(|b| {
            let screens = b.screens();
            screens
                .iter()
                .find(|s| s.is_primary)
                .or_else(|| screens.first())
                .map(|s| s.id.saturating_add(1).cast_signed())
        })
        .unwrap_or(1);
    Ok(Some(Value::Int(main_id)))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformView.nativeIsViewUnderMouse(J)Z", Any)]
pub fn native_is_view_under_mouse<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) else {
        return Ok(Some(Value::from(false)));
    };
    let Some(vrec) = mac.ns_views.read().get(&ptr).cloned() else {
        return Ok(Some(Value::from(false)));
    };
    if vrec.hidden {
        return Ok(Some(Value::from(false)));
    }
    let (px, py) = AwtDisplayState::backend(vm.as_ref()).map_or((0, 0), |b| b.pointer_position());
    let (wx, wy, ww, wh, visible) = if vrec.ns_window_ptr != 0
        && let Some(wrec) = mac.ns_windows.read().get(&vrec.ns_window_ptr).cloned()
    {
        (
            wrec.x.saturating_add(vrec.x),
            wrec.y.saturating_add(vrec.y),
            if vrec.width > 0 {
                vrec.width
            } else {
                wrec.width
            },
            if vrec.height > 0 {
                vrec.height
            } else {
                wrec.height
            },
            wrec.visible,
        )
    } else {
        (vrec.x, vrec.y, vrec.width, vrec.height, false)
    };
    let hit = visible
        && px >= wx
        && py >= wy
        && px < wx.saturating_add(ww.cast_signed())
        && py < wy.saturating_add(wh.cast_signed());
    Ok(Some(Value::from(hit)))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformView.nativeSetAutoResizable(JZ)V", Any)]
pub fn native_set_auto_resizable<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let to_resize = parameters.pop_bool()?;
    let awt_view = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(vrec) = mac.ns_views.write().get_mut(&awt_view)
    {
        vrec.auto_resizable = to_resize;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_platform_view_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(view)) = native_create_view(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(320),
                Value::Int(240),
                Value::Long(0),
            ]),
        )?
        else {
            panic!("expected view handle");
        };
        assert_ne!(view, 0);
        let loc =
            native_get_location_on_screen(thread.clone(), Parameters::new(vec![Value::Long(view)]))
                .await?
                .expect("rect");
        assert!(!loc.is_null());
        assert_eq!(
            native_get_ns_view_display_id(
                thread.clone(),
                Parameters::new(vec![Value::Long(view)])
            )?,
            Some(Value::Int(1))
        );
        assert_eq!(
            native_is_view_under_mouse(thread.clone(), Parameters::new(vec![Value::Long(view)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            native_set_auto_resizable(
                thread,
                Parameters::new(vec![Value::Long(view), Value::from(true)]),
            )?,
            None
        );
        Ok(())
    }
}
