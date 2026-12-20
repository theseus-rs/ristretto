use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WEmbeddedFrame.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WEmbeddedFrame.isPrinterDC(J)Z", Any)]
pub fn is_printer_dc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hdc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let is_printer = Win32AwtState::try_for_vm(vm.as_ref()).is_some_and(|ws| {
        ws.printers
            .read()
            .values()
            .any(|p| p.dc_handle == hdc && hdc != 0)
    });
    Ok(Some(Value::from(is_printer)))
}

#[intrinsic_method(
    "sun/awt/windows/WEmbeddedFrame.notifyModalBlockedImpl(Lsun/awt/windows/WEmbeddedFramePeer;Lsun/awt/windows/WWindowPeer;Z)V",
    Any
)]
pub fn notify_modal_blocked_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _blocked = parameters.pop_bool()?;
    let _blocker_peer = parameters.pop_reference()?;
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WEmbeddedFrame.printBand(J[BIIIIIIIII)V", Any)]
pub fn print_band<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _dest_height = parameters.pop_int()?;
    let _dest_width = parameters.pop_int()?;
    let _dest_y = parameters.pop_int()?;
    let _dest_x = parameters.pop_int()?;
    let _src_height = parameters.pop_int()?;
    let _src_width = parameters.pop_int()?;
    let _src_y = parameters.pop_int()?;
    let _src_x = parameters.pop_int()?;
    let _offset = parameters.pop_int()?;
    let _image_array = parameters.pop_reference()?;
    let _the_hdc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wembeddedframe_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            is_printer_dc(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            notify_modal_blocked_impl(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            print_band(
                thread,
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
