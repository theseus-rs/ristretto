use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CDropTargetContextPeer.addTransfer(JJJ)V", Any)]
pub fn add_transfer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format = parameters.pop_long()?;
    let _native_drop_transfer = parameters.pop_long()?;
    let _native_drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CDropTargetContextPeer.dropDone(JJZZI)V", Any)]
pub fn drop_done<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _drop_action = parameters.pop_int()?;
    let _success = parameters.pop_bool()?;
    let _is_local = parameters.pop_bool()?;
    let _native_drop_transfer = parameters.pop_long()?;
    let _native_drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CDropTargetContextPeer.startTransfer(JJ)J", Any)]
pub fn start_transfer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format = parameters.pop_long()?;
    let _native_drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(awt.next_handle())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_drop_target_context_peer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(xfer)) = start_transfer(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(1)]),
        )?
        else {
            panic!("expected transfer handle");
        };
        assert_ne!(xfer, 0);
        assert_eq!(
            add_transfer(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(xfer), Value::Long(1)]),
            )?,
            None
        );
        assert_eq!(
            drop_done(
                thread,
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Long(xfer),
                    Value::from(false),
                    Value::from(true),
                    Value::Int(1),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
