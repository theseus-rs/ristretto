use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CDragSourceContextPeer.createNativeDragSource(Ljava/awt/Component;JLjava/awt/datatransfer/Transferable;Ljava/awt/event/InputEvent;IIIIJLsun/lwawt/macosx/CImage;III[JLjava/util/Map;)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_native_drag_source_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _jformatmap = parameters.pop()?;
    let _jformats = parameters.pop()?;
    let _jsourceactions = parameters.pop_int()?;
    let _jdragimageoffsety = parameters.pop_int()?;
    let _jdragimageoffsetx = parameters.pop_int()?;
    let _nsdragimage = parameters.pop()?;
    let _jtimestamp = parameters.pop_long()?;
    let _jclickcount = parameters.pop_int()?;
    let _jextmodifiers = parameters.pop_int()?;
    let _jdragposy = parameters.pop_int()?;
    let _jdragposx = parameters.pop_int()?;
    let _jtrigger = parameters.pop()?;
    let _jtransferable = parameters.pop()?;
    let _jnativepeer = parameters.pop_long()?;
    let _jcomponent = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.dnd_handles.write().insert(handle, ());
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDragSourceContextPeer.createNativeDragSource(Ljava/awt/Component;JLjava/awt/datatransfer/Transferable;Ljava/awt/event/InputEvent;IIIIJJIII[JLjava/util/Map;)J",
    GreaterThan(JAVA_8)
)]
pub fn create_native_drag_source_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _jformatmap = parameters.pop()?;
    let _jformats = parameters.pop()?;
    let _jsourceactions = parameters.pop_int()?;
    let _jdragimageoffsety = parameters.pop_int()?;
    let _jdragimageoffsetx = parameters.pop_int()?;
    let _nsdragimageptr = parameters.pop_long()?;
    let _jtimestamp = parameters.pop_long()?;
    let _jclickcount = parameters.pop_int()?;
    let _jextmodifiers = parameters.pop_int()?;
    let _jdragposy = parameters.pop_int()?;
    let _jdragposx = parameters.pop_int()?;
    let _jtrigger = parameters.pop()?;
    let _jtransferable = parameters.pop()?;
    let _jnativepeer = parameters.pop_long()?;
    let _jcomponent = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.dnd_handles.write().insert(handle, ());
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CDragSourceContextPeer.doDragging(J)V", Any)]
pub fn do_dragging<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_drag_source = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDragSourceContextPeer.releaseNativeDragSource(J)V",
    Any
)]
pub fn release_native_drag_source<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_drag_source = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        mac.dnd_handles.write().remove(&native_drag_source);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_drag_source_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(handle)) = create_native_drag_source_1(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?
        else {
            panic!("expected drag handle");
        };
        assert_ne!(handle, 0);
        assert_eq!(
            do_dragging(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        assert_eq!(
            release_native_drag_source(thread, Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_create_native_drag_source_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let Some(Value::Long(handle)) = create_native_drag_source_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?
        else {
            panic!("expected drag handle");
        };
        assert_ne!(handle, 0);
        Ok(())
    }
}
