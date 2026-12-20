use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WScrollPanePeer._getHScrollbarHeight()I", Any)]
pub fn get_hscrollbar_height<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(17)))
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer._getVScrollbarWidth()I", Any)]
pub fn get_vscrollbar_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(17)))
}

#[intrinsic_method(
    "sun/awt/windows/WScrollPanePeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::ScrollPane)?;
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer.getOffset(I)I", Any)]
pub fn get_offset<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let orient = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    let offset = if hwnd != 0
        && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(w) = win_state.widgets.read().get(&hwnd)
    {
        if orient == 0 {
            w.scroll_pos_x
        } else {
            w.scroll_pos_y
        }
    } else {
        0
    };
    Ok(Some(Value::Int(offset)))
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer.setInsets()V", Any)]
pub fn set_insets<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if !this.is_null()
        && let Ok(obj) = this.as_object_ref()
        && let Ok(insets) = obj.value("insets_")
        && !insets.is_null()
        && let Ok(mut iobj) = insets.as_object_mut()
    {
        let _ = iobj.set_value("top", Value::Int(0));
        let _ = iobj.set_value("left", Value::Int(0));
        let _ = iobj.set_value("bottom", Value::Int(0));
        let _ = iobj.set_value("right", Value::Int(0));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer.setScrollPosition(II)V", Any)]
pub fn set_scroll_position<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.scroll_pos_x = x;
            w.scroll_pos_y = y;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollPanePeer.setSpans(IIII)V", Any)]
pub fn set_spans<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _child_height = parameters.pop_int()?;
    let _child_width = parameters.pop_int()?;
    let _parent_height = parameters.pop_int()?;
    let _parent_width = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wscrollpanepeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_hscrollbar_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(17))
        );
        assert_eq!(
            get_vscrollbar_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(17))
        );
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_offset(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Int(0))
        );
        assert_eq!(set_insets(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_scroll_position(
                thread.clone(),
                Parameters::new(vec![Value::Int(10), Value::Int(20)]),
            )?,
            None
        );
        assert_eq!(
            set_spans(
                thread,
                Parameters::new(vec![
                    Value::Int(100),
                    Value::Int(100),
                    Value::Int(200),
                    Value::Int(200),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
