use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSView.addSubview(JJ)V", Any)]
pub fn add_subview<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let subview_ptr = parameters.pop_long()?;
    let view_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let mut views = mac.ns_views.write();
        let parent_win = views.get(&view_ptr).map_or(0, |v| v.ns_window_ptr);
        if let Some(parent) = views.get_mut(&view_ptr)
            && !parent.subviews.contains(&subview_ptr)
        {
            parent.subviews.push(subview_ptr);
        }
        if let Some(sub) = views.get_mut(&subview_ptr) {
            sub.superview_ptr = view_ptr;
            if parent_win != 0 {
                sub.ns_window_ptr = parent_win;
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSView.removeFromSuperview(J)V", Any)]
pub fn remove_from_superview<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let view_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let mut views = mac.ns_views.write();
        let super_ptr = views.get(&view_ptr).map_or(0, |v| v.superview_ptr);
        if super_ptr != 0
            && let Some(parent) = views.get_mut(&super_ptr)
        {
            parent.subviews.retain(|&s| s != view_ptr);
        }
        if let Some(v) = views.get_mut(&view_ptr) {
            v.superview_ptr = 0;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSView.setFrame(JIIII)V", Any)]
pub fn set_frame<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let view_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(v) = mac.ns_views.write().get_mut(&view_ptr)
    {
        v.x = x;
        v.y = y;
        v.width = u32::try_from(w.max(0)).unwrap_or(0);
        v.height = u32::try_from(h.max(0)).unwrap_or(0);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSView.setHidden(JZ)V", Any)]
pub fn set_hidden<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let to_hide = parameters.pop_bool()?;
    let view_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(v) = mac.ns_views.write().get_mut(&view_ptr)
    {
        v.hidden = to_hide;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CWrapper$NSView.setToolTip(JLjava/lang/String;)V",
    Any
)]
pub fn set_tool_tip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let msg = parameters.pop()?;
    let view_ptr = parameters.pop_long()?;
    let text = if msg.is_null() {
        String::new()
    } else {
        msg.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(v) = mac.ns_views.write().get_mut(&view_ptr)
    {
        v.tooltip = text;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CWrapper$NSView.window(J)J", Any)]
pub fn window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let view_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mut win_ptr = 0i64;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let views = mac.ns_views.read();
        let mut cur = view_ptr;
        for _ in 0..32 {
            let Some(v) = views.get(&cur) else {
                break;
            };
            if v.ns_window_ptr != 0 {
                win_ptr = v.ns_window_ptr;
                break;
            }
            if v.superview_ptr == 0 || v.superview_ptr == cur {
                break;
            }
            cur = v.superview_ptr;
        }
    }
    Ok(Some(Value::Long(win_ptr)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::lwawt::macosx::cplatformview;

    #[tokio::test]
    async fn test_ns_view_operations() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(parent)) = cplatformview::native_create_view(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(200),
                Value::Int(200),
                Value::Long(0),
            ]),
        )?
        else {
            panic!("expected parent view");
        };
        let Some(Value::Long(child)) = cplatformview::native_create_view(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(50),
                Value::Int(50),
                Value::Long(0),
            ]),
        )?
        else {
            panic!("expected child view");
        };
        assert_eq!(
            add_subview(
                thread.clone(),
                Parameters::new(vec![Value::Long(parent), Value::Long(child)]),
            )?,
            None
        );
        assert_eq!(
            set_frame(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(child),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(60),
                    Value::Int(40),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_hidden(
                thread.clone(),
                Parameters::new(vec![Value::Long(child), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            set_tool_tip(
                thread.clone(),
                Parameters::new(vec![Value::Long(child), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            window(thread.clone(), Parameters::new(vec![Value::Long(child)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            remove_from_superview(thread, Parameters::new(vec![Value::Long(child)]))?,
            None
        );
        Ok(())
    }
}
