use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, WindowState};
use std::sync::Arc;

const NS_WINDOW_BELOW: i32 = -1;
const NS_WINDOW_OUT: i32 = 0;

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.addChildWindow(JJI)V", Any)]
pub fn add_child_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _order = parameters.pop_int()?;
    let child_ptr = parameters.pop_long()?;
    let parent_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let mut wins = mac.ns_windows.write();
        if let Some(parent) = wins.get_mut(&parent_ptr)
            && !parent.children.contains(&child_ptr)
        {
            parent.children.push(child_ptr);
        }
        if let Some(child) = wins.get_mut(&child_ptr) {
            child.owner_ptr = parent_ptr;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.canBecomeMainWindow(J)Z", Any)]
pub fn can_become_main_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let can = MacOsAwtState::try_for_vm(vm.as_ref()).is_some_and(|mac| {
        mac.ns_windows
            .read()
            .get(&window_ptr)
            .is_some_and(|r| r.enabled && (r.style_bits & 134_217_728) == 0)
    });
    Ok(Some(Value::from(can)))
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.close(J)V", Any)]
pub fn close<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = awt.windows.write().get_mut(&window_ptr)
    {
        rec.mapped = false;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.visible = false;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_visible(w, false);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.deminiaturize(J)V", Any)]
pub fn deminiaturize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.iconified = false;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(w, WindowState::Normal);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.isKeyWindow(J)Z", Any)]
pub fn is_key_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let is_key = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.read().get(&window_ptr)
    {
        if let Some(wid) = rec.backend_window
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            backend.focused_window() == Some(wid)
        } else {
            AwtDisplayState::try_for_vm(vm.as_ref())
                .is_some_and(|awt| *awt.focused_native.read() == window_ptr)
        }
    } else {
        false
    };
    Ok(Some(Value::from(is_key)))
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.isZoomed(J)Z", Any)]
pub fn is_zoomed<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let zoomed = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.read().get(&window_ptr)
    {
        if let Some(wid) = rec.backend_window
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            backend.state(wid) == WindowState::MaximizedBoth || rec.zoomed
        } else {
            rec.zoomed
        }
    } else {
        false
    };
    Ok(Some(Value::from(zoomed)))
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.makeFirstResponder(JJ)V", Any)]
pub fn make_first_responder<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let responder_ptr = parameters.pop_long()?;
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&window_ptr)
    {
        rec.first_responder = responder_ptr;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.makeKeyAndOrderFront(J)V", Any)]
pub fn make_key_and_order_front<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        if let Some(rec) = awt.windows.write().get_mut(&window_ptr) {
            rec.mapped = true;
        }
        *awt.focused_native.write() = window_ptr;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.visible = true;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_visible(w, true);
            let _ = backend.to_front(w);
            let _ = backend.focus_window(w);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.makeKeyWindow(J)V", Any)]
pub fn make_key_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        *awt.focused_native.write() = window_ptr;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(w) = mac
            .ns_windows
            .read()
            .get(&window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.focus_window(w);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.makeMainWindow(J)V", Any)]
pub fn make_main_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        *awt.focused_native.write() = window_ptr;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(w) = mac
            .ns_windows
            .read()
            .get(&window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.focus_window(w);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.miniaturize(J)V", Any)]
pub fn miniaturize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.iconified = true;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(w, WindowState::Iconified);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.orderFront(J)V", Any)]
pub fn order_front<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = awt.windows.write().get_mut(&window_ptr)
    {
        rec.mapped = true;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.visible = true;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_visible(w, true);
            let _ = backend.to_front(w);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.orderFrontRegardless(J)V", Any)]
pub fn order_front_regardless<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    order_front(thread, parameters)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.orderOut(J)V", Any)]
pub fn order_out<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close(thread, parameters)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.orderWindow(JIJ)V", Any)]
pub fn order_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _relative_to_ptr = parameters.pop_long()?;
    let order = parameters.pop_int()?;
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.visible = order != NS_WINDOW_OUT;
                r.backend_window
            })
        };
        if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(rec) = awt.windows.write().get_mut(&window_ptr)
        {
            rec.mapped = order != NS_WINDOW_OUT;
        }
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            match order {
                NS_WINDOW_OUT => {
                    let _ = backend.set_visible(w, false);
                }
                NS_WINDOW_BELOW => {
                    let _ = backend.set_visible(w, true);
                    let _ = backend.to_back(w);
                }
                // NS_WINDOW_ABOVE and default
                _ => {
                    let _ = backend.set_visible(w, true);
                    let _ = backend.to_front(w);
                }
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.removeChildWindow(JJ)V", Any)]
pub fn remove_child_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let child_ptr = parameters.pop_long()?;
    let parent_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let mut wins = mac.ns_windows.write();
        if let Some(parent) = wins.get_mut(&parent_ptr) {
            parent.children.retain(|&c| c != child_ptr);
        }
        if let Some(child) = wins.get_mut(&child_ptr)
            && child.owner_ptr == parent_ptr
        {
            child.owner_ptr = 0;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.setAlphaValue(JF)V", Any)]
pub fn set_alpha_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let alpha = parameters.pop_float()?.clamp(0.0, 1.0);
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.alpha = alpha;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_opacity(w, alpha);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.setBackgroundColor(JI)V", Any)]
pub fn set_background_color<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rgb = parameters.pop_int()?;
    let window_ptr = parameters.pop_long()?;
    let argb = rgb.cast_unsigned();
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = awt.windows.write().get_mut(&window_ptr)
    {
        rec.background = argb;
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&window_ptr)
    {
        rec.background_argb = argb;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.setLevel(JI)V", Any)]
pub fn set_level<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let level = parameters.pop_int()?;
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|r| {
                r.level = level;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_always_on_top(w, level > 0);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.setOpaque(JZ)V", Any)]
pub fn set_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let opaque = parameters.pop_bool()?;
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&window_ptr)
    {
        rec.opaque = opaque;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSWindow.zoom(J)V", Any)]
pub fn zoom<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let info = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).map(|r| {
                r.zoomed = !r.zoomed;
                (r.backend_window, r.zoomed)
            })
        };
        if let Some((Some(w), zoomed)) = info
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(
                w,
                if zoomed {
                    WindowState::MaximizedBoth
                } else {
                    WindowState::Normal
                },
            );
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::lwawt::macosx::cplatformwindow;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_ns_window_operations() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(win)) = cplatformwindow::native_create_ns_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(2),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(400.0),
                Value::Double(300.0),
            ]),
        )?
        else {
            panic!("expected window handle");
        };

        assert_eq!(
            can_become_main_window(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            make_key_and_order_front(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            is_key_window(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            is_zoomed(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            zoom(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            is_zoomed(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            miniaturize(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            deminiaturize(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            make_key_window(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            make_main_window(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            make_first_responder(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            order_front(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            order_front_regardless(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            order_window(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Int(1), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            add_child_window(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Long(99), Value::Int(1)]),
            )?,
            None
        );
        assert_eq!(
            remove_child_window(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Long(99)]),
            )?,
            None
        );
        assert_eq!(
            set_alpha_value(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Float(0.75)]),
            )?,
            None
        );
        assert_eq!(
            set_background_color(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Int(0x00FF_0000)]),
            )?,
            None
        );
        assert_eq!(
            set_level(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Int(1)]),
            )?,
            None
        );
        assert_eq!(
            set_opaque(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::from(false)]),
            )?,
            None
        );
        assert_eq!(
            order_out(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            close(thread, Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        Ok(())
    }
}
