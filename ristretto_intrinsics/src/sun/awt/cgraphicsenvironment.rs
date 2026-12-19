use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, ensure_event_pump_started};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/CGraphicsEnvironment.deregisterDisplayReconfiguration(J)V",
    Any
)]
pub fn deregister_display_reconfiguration<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/CGraphicsEnvironment.getDisplayIDs()[I", Any)]
pub fn get_display_i_ds<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let screens = AwtDisplayState::backend(vm.as_ref()).map_or_default(|b| b.screens());
    let ids: Vec<i32> = if screens.is_empty() {
        vec![1]
    } else {
        screens
            .iter()
            .map(|s| s.id.saturating_add(1).cast_signed())
            .collect()
    };
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(ids));
    Ok(Some(arr))
}

#[intrinsic_method("sun/awt/CGraphicsEnvironment.getMainDisplayID()I", Any)]
pub fn get_main_display_id<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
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

#[intrinsic_method("sun/awt/CGraphicsEnvironment.initCocoa()V", LessThanOrEqual(JAVA_8))]
pub async fn init_cocoa<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = MacOsAwtState::for_vm(vm.as_ref())?;
    ensure_event_pump_started(&thread, None).await;
    Ok(None)
}

#[intrinsic_method("sun/awt/CGraphicsEnvironment.registerDisplayReconfiguration()J", Any)]
pub fn register_display_reconfiguration<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(state.next_handle())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_deregister_display_reconfiguration() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            deregister_display_reconfiguration(thread, Parameters::new(vec![Value::Long(1)]))?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_display_i_ds() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let val = get_display_i_ds(thread, Parameters::default())?.expect("array");
        assert_eq!(val.as_int_vec_ref()?.to_vec(), vec![1]);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_main_display_id() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_main_display_id(thread, Parameters::default())?,
            Some(Value::Int(1))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_cocoa() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(init_cocoa(thread, Parameters::default()).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_display_reconfiguration() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(handle)) =
            register_display_reconfiguration(thread, Parameters::default())?
        else {
            panic!("expected long handle");
        };
        assert_ne!(handle, 0);
        Ok(())
    }
}
