use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, NsViewRecord};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPlatformComponent.nativeCreateComponent(J)J", Any)]
pub fn native_create_component<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window_layer = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    mac.ns_views.write().insert(
        ptr,
        NsViewRecord {
            ns_window_ptr: 0,
            window_layer_ptr: window_layer,
            superview_ptr: 0,
            subviews: Vec::new(),
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            hidden: false,
            auto_resizable: false,
            tooltip: String::new(),
            platform_view: None,
        },
    );
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformComponent.nativeSetBounds(JIIII)V", Any)]
pub fn native_set_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_views.write().get_mut(&ptr)
    {
        rec.x = x;
        rec.y = y;
        rec.width = u32::try_from(w.max(0)).unwrap_or(0);
        rec.height = u32::try_from(h.max(0)).unwrap_or(0);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_component_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(ptr)) =
            native_create_component(thread.clone(), Parameters::new(vec![Value::Long(0)]))?
        else {
            panic!("expected component ptr");
        };
        assert_ne!(ptr, 0);
        assert_eq!(
            native_set_bounds(
                thread,
                Parameters::new(vec![
                    Value::Long(ptr),
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(100),
                    Value::Int(50),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
