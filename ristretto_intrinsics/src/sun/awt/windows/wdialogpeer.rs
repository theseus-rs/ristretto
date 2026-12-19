use crate::sun::awt::windows::wcomponentpeer::{hide_peer_handle, show_peer_handle};
use crate::sun::awt::windows::wobjectpeer::{
    Win32WidgetKind, create_top_level_peer, target_bool_field,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, WindowKind};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WDialogPeer.createAwtDialog(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create_awt_dialog<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let undecorated = target_bool_field(&this, "undecorated", false);
    let modal = target_bool_field(&this, "modal", false);
    let _ = create_top_level_peer(
        vm.as_ref(),
        &this,
        &parent,
        Win32WidgetKind::Dialog,
        WindowKind::Dialog,
        !undecorated,
        modal,
    )?;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDialogPeer.endModal()V", Any)]
pub fn end_modal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    hide_peer_handle(vm.as_ref(), &this);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDialogPeer.pSetIMMOption(Ljava/lang/String;)V", Any)]
pub fn p_set_immoption<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _option = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDialogPeer.showModal()V", Any)]
pub fn show_modal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    show_peer_handle(vm.as_ref(), &this);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdialogpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create_awt_dialog(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(show_modal(thread.clone(), Parameters::default())?, None);
        assert_eq!(end_modal(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            p_set_immoption(thread, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
