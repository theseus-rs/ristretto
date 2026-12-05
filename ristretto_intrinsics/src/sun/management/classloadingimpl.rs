use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[intrinsic_method("sun/management/ClassLoadingImpl.setVerboseClass(Z)V", Any)]
pub fn set_verbose_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_bool()?;
    let vm = thread.vm()?;
    vm.metrics().verbose_class.store(value, Ordering::Relaxed);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_set_verbose_class() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert!(!vm.metrics().verbose_class.load(Ordering::Relaxed));
        let result = set_verbose_class(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        assert!(result.is_none());
        assert!(vm.metrics().verbose_class.load(Ordering::Relaxed));
        let _ = set_verbose_class(thread, Parameters::new(vec![Value::from(false)]))?;
        assert!(!vm.metrics().verbose_class.load(Ordering::Relaxed));
        Ok(())
    }
}
