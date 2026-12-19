use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WBufferStrategy.getDrawBuffer(Ljava/awt/Component;)Ljava/awt/Image;",
    Equal(JAVA_8)
)]
pub fn get_draw_buffer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let comp = parameters.pop()?;
    if !comp.is_null()
        && let Ok(obj) = comp.as_object_ref()
        && let Ok(bs) = obj.value("bufferStrategy")
        && !bs.is_null()
        && let Ok(bs_obj) = bs.as_object_ref()
        && let Ok(buf) = bs_obj.value("drawBuffer")
    {
        return Ok(Some(buf));
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/awt/windows/WBufferStrategy.initIDs(Ljava/lang/Class;)V",
    Equal(JAVA_8)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _component_class = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wbufferstrategy_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_ids(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_draw_buffer(thread, Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
