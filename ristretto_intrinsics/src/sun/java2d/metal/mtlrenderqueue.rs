use crate::sun::java2d::pipe::buffered_pipeline::flush_buffer as flush_buffer_impl;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLRenderQueue.flushBuffer(JI)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn flush_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let limit = parameters.pop_int()?;
    let buf = parameters.pop_long()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    flush_buffer_impl(vm.as_ref(), &this, buf, limit)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_flush_buffer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            flush_buffer(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))?,
            None
        );
        Ok(())
    }
}
