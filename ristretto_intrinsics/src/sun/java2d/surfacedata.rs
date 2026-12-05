use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/SurfaceData.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/SurfaceData.isOpaqueGray(Ljava/awt/image/IndexColorModel;)Z",
    Any
)]
pub fn is_opaque_gray<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let icm = parameters.pop()?;
    if icm.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let is_gray_opaque = icm
        .as_object_ref()?
        .value("allgrayopaque")
        .ok()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(false);
    Ok(Some(Value::from(is_gray_opaque)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_opaque_gray() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_opaque_gray(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }
}
