use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WPageDialogPeer._show()Z", Any)]
pub fn show<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    // No native page setup dialog is displayed; return false (dialog canceled cleanly).
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_show() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = show(thread, Parameters::default()).expect("show");
        assert_eq!(result, Some(Value::from(false)));
    }
}
