use crate::sun::font::engine::FontEngine;
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn free_native_scaler_context_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    engine.remove_context(p_context);
    Ok(None)
}

#[intrinsic_method(
    "sun/font/NativeStrikeDisposer.freeNativeScalerContext(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn free_native_scaler_context<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    free_native_scaler_context_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/font/NativeStrikeDisposer.freeNativeScalerContext(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn free_native_scaler_context_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    free_native_scaler_context_impl(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_free_native_scaler_context() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = free_native_scaler_context(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_free_native_scaler_context_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            free_native_scaler_context_linux_ge_v11(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
