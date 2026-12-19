use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{DesktopAction, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XDesktopPeer.gnome_url_show([B)Z", Any)]
pub fn gnome_url_show<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let uri_bytes = parameters.pop()?;
    if uri_bytes.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let raw: Vec<u8> = uri_bytes
        .as_byte_vec_ref()?
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b.cast_unsigned())
        .collect();
    let url = String::from_utf8_lossy(&raw).into_owned();
    let vm = thread.vm()?;
    let ok = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.desktop_action(DesktopAction::Browse(url))?
    } else {
        false
    };
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method("sun/awt/X11/XDesktopPeer.init(IZ)Z", Any)]
pub fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _verbose = parameters.pop_bool()?;
    let _gtk_version = parameters.pop_int()?;
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}
