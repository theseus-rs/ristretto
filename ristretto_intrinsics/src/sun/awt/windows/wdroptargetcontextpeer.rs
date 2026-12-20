use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WDropTargetContextPeer.dropDone(JZI)V", Any)]
pub fn drop_done<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _actions = parameters.pop_int()?;
    let _success = parameters.pop_bool()?;
    let _drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WDropTargetContextPeer.getData(JJ)Ljava/lang/Object;",
    Any
)]
pub fn get_data<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format = parameters.pop_long()?;
    let _drop_target = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Object(None)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdroptargetcontextpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            drop_done(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::from(true), Value::Int(1)]),
            )?,
            None
        );
        assert_eq!(
            get_data(
                thread,
                Parameters::new(vec![Value::Long(0), Value::Long(13)]),
            )?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
