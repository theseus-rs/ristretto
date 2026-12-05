use crate::jdk::internal::foreign::abi::native_call::free_upcall_stub;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/foreign/abi/UpcallStubs.freeUpcallStub0(J)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn free_upcall_stub_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let addr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let freed = free_upcall_stub(vm.as_ref(), addr);
    Ok(Some(Value::from(freed)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/UpcallStubs.registerNatives()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_free_upcall_stub_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_upcall_stub_0(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
