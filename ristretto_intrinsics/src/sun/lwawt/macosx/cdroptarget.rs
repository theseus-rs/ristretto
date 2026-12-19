use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CDropTarget.createNativeDropTarget(Ljava/awt/dnd/DropTarget;Ljava/awt/Component;Ljava/awt/peer/ComponentPeer;J)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_native_drop_target_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_peer = parameters.pop_long()?;
    let _component_peer = parameters.pop()?;
    let _component = parameters.pop()?;
    let _drop_target = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.dnd_handles.write().insert(handle, ());
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDropTarget.createNativeDropTarget(Ljava/awt/dnd/DropTarget;Ljava/awt/Component;J)J",
    GreaterThan(JAVA_8)
)]
pub fn create_native_drop_target_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _jnativepeer = parameters.pop_long()?;
    let _jcomponent = parameters.pop()?;
    let _jdroptarget = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.dnd_handles.write().insert(handle, ());
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CDropTarget.releaseNativeDropTarget(J)V", Any)]
pub fn release_native_drop_target<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        mac.dnd_handles.write().remove(&native_drop_target);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_drop_target_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(handle)) = create_native_drop_target_1(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Long(0),
            ]),
        )?
        else {
            panic!("expected drop target handle");
        };
        assert_ne!(handle, 0);
        assert_eq!(
            release_native_drop_target(thread, Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_create_native_drop_target_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let Some(Value::Long(handle)) = create_native_drop_target_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Long(0),
            ]),
        )?
        else {
            panic!("expected drop target handle");
        };
        assert_ne!(handle, 0);
        Ok(())
    }
}
