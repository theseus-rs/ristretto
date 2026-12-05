use crate::management::gc_info::{
    current_pool_snapshot, get_all_memory_managers, get_all_memory_pools, make_memory_usage,
};
use crate::management::state::ManagementState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/management/MemoryImpl.getMemoryManagers0()[Ljava/lang/management/MemoryManagerMXBean;",
    Any
)]
pub async fn get_memory_managers_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(get_all_memory_managers(&thread).await?))
}

#[intrinsic_method(
    "sun/management/MemoryImpl.getMemoryPools0()[Ljava/lang/management/MemoryPoolMXBean;",
    Any
)]
pub async fn get_memory_pools_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(get_all_memory_pools(&thread).await?))
}

#[intrinsic_method(
    "sun/management/MemoryImpl.getMemoryUsage0(Z)Ljava/lang/management/MemoryUsage;",
    Any
)]
pub async fn get_memory_usage_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let heap = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let (init, used, committed, max) = current_pool_snapshot(vm.as_ref(), heap)?;
    let usage = make_memory_usage(&thread, init, used, committed, max).await?;
    Ok(Some(usage))
}

#[intrinsic_method("sun/management/MemoryImpl.setVerboseGC(Z)V", Any)]
pub fn set_verbose_gc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_bool()?;
    let vm = thread.vm()?;
    vm.garbage_collector().set_verbose(value);
    if let Ok(state) = ManagementState::for_vm(vm.as_ref()) {
        state.sync_verbose_gc(value);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::FlatReference;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_classloader::Reference;
    #[cfg(not(target_family = "wasm"))]
    use std::time::Duration;

    #[tokio::test]
    async fn test_get_memory_managers_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_memory_managers_0(thread, Parameters::default())
            .await
            .expect("get memory managers")
            .expect("memory managers");
        let reference = result.as_reference().expect("memory managers reference");
        let FlatReference::Array(managers) = &*reference else {
            panic!("expected an object array");
        };
        assert_eq!(
            "[Ljava/lang/management/MemoryManagerMXBean;",
            managers.class.name()
        );
        assert_eq!(2, managers.len());
        let gc_value = managers.get(0).expect("gc element");
        let gc_obj = gc_value.as_object_ref().expect("gc object");
        assert!(
            matches!(
                gc_obj.class().name(),
                "com/sun/management/internal/GarbageCollectorExtImpl"
                    | "sun/management/GarbageCollectorImpl"
            ),
            "unexpected GC class: {}",
            gc_obj.class().name()
        );
        let meta_value = managers.get(1).expect("metaspace manager element");
        let meta_obj = meta_value.as_object_ref().expect("metaspace object");
        assert_eq!("sun/management/MemoryManagerImpl", meta_obj.class().name());
    }

    #[tokio::test]
    async fn test_get_memory_pools_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_memory_pools_0(thread, Parameters::default())
            .await
            .expect("get memory pools")
            .expect("memory pools");
        let reference = result.as_reference().expect("memory pools reference");
        let FlatReference::Array(pools) = &*reference else {
            panic!("expected an object array");
        };
        assert_eq!(
            "[Ljava/lang/management/MemoryPoolMXBean;",
            pools.class.name()
        );
        assert_eq!(2, pools.len());
    }

    #[tokio::test]
    async fn test_get_memory_usage_0_heap() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_memory_usage_0(thread, Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("heap usage");
        let usage = result.as_object_ref()?;
        assert_eq!("java/lang/management/MemoryUsage", usage.class().name());

        let init = usage.value("init")?.as_i64()?;
        let used = usage.value("used")?.as_i64()?;
        let committed = usage.value("committed")?.as_i64()?;
        let max = usage.value("max")?.as_i64()?;
        assert_eq!(0, init);
        assert!(used >= 0);
        assert!(committed >= used);
        assert_eq!(-1, max);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_get_memory_usage_0_heap_after_collection() -> Result<()> {
        const ARRAY_BYTES: usize = 1024 * 1024;
        let (vm, thread) = crate::test::thread().await?;
        let array_bytes = i64::try_from(ARRAY_BYTES)?;
        let retained = Value::new_object(
            vm.garbage_collector(),
            Reference::ByteArray(vec![42; ARRAY_BYTES]),
        );
        let before = get_memory_usage_0(thread.clone(), Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("heap usage");
        let before_used = before.as_object_ref()?.value("used")?.as_i64()?;
        assert!(before_used >= array_bytes);
        let mut retained_used = before_used;

        for _ in 0..2 {
            let completed = vm.garbage_collector().statistics()?.collections_completed;
            vm.gc();
            tokio::time::timeout(Duration::from_secs(5), async {
                while vm.garbage_collector().statistics()?.collections_completed == completed {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok::<_, ristretto_types::Error>(())
            })
            .await
            .expect("collection completed")?;

            let after =
                get_memory_usage_0(thread.clone(), Parameters::new(vec![Value::from(true)]))
                    .await?
                    .expect("heap usage");
            let usage = after.as_object_ref()?;
            let used = usage.value("used")?.as_i64()?;
            let committed = usage.value("committed")?.as_i64()?;
            // Bootstrap temporaries can be collected while the array survives.
            assert!(used >= array_bytes, "live array usage was lost during GC");
            retained_used = used;
            assert!(committed >= used);
            let array = retained.as_reference()?;
            let bytes = array.as_byte_vec_ref()?;
            assert_eq!(bytes.len(), ARRAY_BYTES);
            assert!(bytes.iter().all(|&byte| byte == 42));
        }
        drop(retained);
        vm.garbage_collector().collect_full()?;
        let released = get_memory_usage_0(thread, Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("heap usage");
        let released_used = released.as_object_ref()?.value("used")?.as_i64()?;
        assert!(
            retained_used - released_used >= array_bytes,
            "collected array still counted as live"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_memory_usage_0_non_heap() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_memory_usage_0(thread, Parameters::new(vec![Value::from(false)]))
            .await?
            .expect("non-heap usage");
        let usage = result.as_object_ref()?;
        assert_eq!("java/lang/management/MemoryUsage", usage.class().name());

        let init = usage.value("init")?.as_i64()?;
        let used = usage.value("used")?.as_i64()?;
        let committed = usage.value("committed")?.as_i64()?;
        let max = usage.value("max")?.as_i64()?;
        assert_eq!(0, init);
        assert!(used >= 0);
        assert!(committed >= used);
        assert_eq!(-1, max);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_verbose_gc() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert!(!vm.garbage_collector().verbose());
        let result = set_verbose_gc(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        assert!(result.is_none());
        assert!(vm.garbage_collector().verbose());
        let _ = set_verbose_gc(thread, Parameters::new(vec![Value::from(false)]))?;
        assert!(!vm.garbage_collector().verbose());
        Ok(())
    }
}
