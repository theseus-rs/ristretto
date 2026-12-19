use crate::sun::awt::windows::wobjectpeer::{Win32AwtState, peer_pdata};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WCheckboxMenuItemPeer.setState(Z)V", Any)]
pub fn set_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(m) = win_state.menus.write().get_mut(&id)
        {
            m.checked = on;
            m.is_checkbox = true;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_set_state() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_state(thread, Parameters::new(vec![Value::from(true)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
