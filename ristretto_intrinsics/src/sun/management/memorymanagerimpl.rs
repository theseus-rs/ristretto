use crate::management::gc_info::get_manager_memory_pools;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/management/MemoryManagerImpl.getMemoryPools0()[Ljava/lang/management/MemoryPoolMXBean;",
    Any
)]
pub async fn get_memory_pools_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_manager_memory_pools(&thread, parameters).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::gc_info::make_gc_manager;
    use ristretto_classloader::FlatReference;

    #[tokio::test]
    async fn test_get_memory_pools_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = make_gc_manager(&thread).await?;
        let result = get_memory_pools_0(thread, Parameters::new(vec![gc]))
            .await?
            .expect("pools");
        let reference = result.as_reference()?;
        let FlatReference::Array(pools) = &*reference else {
            panic!("expected object array");
        };
        assert_eq!(1, pools.len());
        Ok(())
    }
}
