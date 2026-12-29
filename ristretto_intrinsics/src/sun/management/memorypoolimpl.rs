use crate::management::gc_info::{
    current_pool_snapshot, make_gc_manager, make_memory_usage, make_metaspace_manager, pool_is_heap,
};
use crate::management::state::ManagementState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.getCollectionUsage0()Ljava/lang/management/MemoryUsage;",
    Any
)]
pub async fn get_collection_usage_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference().ok().flatten();
    if !pool_is_heap(this_ref.as_ref()) {
        // Non-heap pools do not support collection usage (MemoryPoolMXBean spec returns null).
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let max = if gc.max_heap_bytes() == usize::MAX {
        -1
    } else {
        i64::try_from(gc.max_heap_bytes()).unwrap_or(i64::MAX)
    };
    let (used, committed) = if let Some(rec) = gc.last_gc_record() {
        let u = i64::try_from(rec.used_after).unwrap_or(i64::MAX);
        let c = i64::try_from(rec.committed_after)
            .unwrap_or(i64::MAX)
            .max(u);
        (u, c)
    } else {
        (0, 0)
    };
    Ok(Some(
        make_memory_usage(&thread, 0, used, committed, max).await?,
    ))
}

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.getMemoryManagers0()[Ljava/lang/management/MemoryManagerMXBean;",
    Any
)]
pub async fn get_memory_managers_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let manager = if is_heap {
        make_gc_manager(&thread).await?
    } else {
        make_metaspace_manager(&thread).await?
    };
    let vm = thread.vm()?;
    let array_class = thread
        .class("[Ljava/lang/management/MemoryManagerMXBean;")
        .await?;
    let reference = Reference::try_from((array_class, vec![manager]))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.getPeakUsage0()Ljava/lang/management/MemoryUsage;",
    Any
)]
pub async fn get_peak_usage_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let (init, used, committed, max) = current_pool_snapshot(vm.as_ref(), is_heap)?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let (peak_used, peak_committed) = if is_heap {
        let gc_peak = i64::try_from(vm.garbage_collector().peak_heap_bytes()).unwrap_or(i64::MAX);
        let pool = state.heap_pool.read();
        let pu = pool.peak_used.max(used).max(gc_peak);
        let pc = pool.peak_committed.max(committed).max(pu);
        (pu, pc)
    } else {
        let pool = state.metaspace_pool.read();
        let pu = pool.peak_used.max(used);
        let pc = pool.peak_committed.max(committed).max(pu);
        (pu, pc)
    };
    Ok(Some(
        make_memory_usage(&thread, init, peak_used, peak_committed, max).await?,
    ))
}

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.getUsage0()Ljava/lang/management/MemoryUsage;",
    Any
)]
pub async fn get_usage_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let (init, used, committed, max) = current_pool_snapshot(vm.as_ref(), is_heap)?;
    Ok(Some(
        make_memory_usage(&thread, init, used, committed, max).await?,
    ))
}

#[intrinsic_method("sun/management/MemoryPoolImpl.resetPeakUsage0()V", Any)]
pub fn reset_peak_usage_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    if is_heap {
        vm.garbage_collector().reset_peak_heap_bytes();
        let gc_stats = vm.garbage_collector().statistics()?;
        let used = i64::try_from(gc_stats.bytes_live).unwrap_or(i64::MAX);
        let committed = i64::try_from(gc_stats.committed_heap_bytes)
            .unwrap_or(i64::MAX)
            .max(used);
        let mut pool = state.heap_pool.write();
        pool.peak_used = used;
        pool.peak_committed = committed;
    } else {
        let used = i64::try_from(
            vm.metrics()
                .loaded_class_bytes
                .load(std::sync::atomic::Ordering::Relaxed),
        )
        .unwrap_or(i64::MAX);
        let mut pool = state.metaspace_pool.write();
        pool.peak_used = used;
        pool.peak_committed = used;
    }
    Ok(None)
}

#[intrinsic_method("sun/management/MemoryPoolImpl.setCollectionThreshold0(JJ)V", Any)]
pub fn set_collection_threshold_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_threshold = parameters.pop_long()?;
    let _current = parameters.pop_long()?;
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    if is_heap {
        state.heap_pool.write().collection_threshold = new_threshold;
    } else {
        state.metaspace_pool.write().collection_threshold = new_threshold;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.setPoolCollectionSensor(Lsun/management/Sensor;)V",
    Any
)]
pub fn set_pool_collection_sensor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sensor = parameters.pop()?;
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let opt = if sensor.is_null() { None } else { Some(sensor) };
    if is_heap {
        state.heap_pool.write().collection_sensor = opt;
    } else {
        state.metaspace_pool.write().collection_sensor = opt;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/management/MemoryPoolImpl.setPoolUsageSensor(Lsun/management/Sensor;)V",
    Any
)]
pub fn set_pool_usage_sensor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sensor = parameters.pop()?;
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let opt = if sensor.is_null() { None } else { Some(sensor) };
    if is_heap {
        state.heap_pool.write().usage_sensor = opt;
    } else {
        state.metaspace_pool.write().usage_sensor = opt;
    }
    Ok(None)
}

#[intrinsic_method("sun/management/MemoryPoolImpl.setUsageThreshold0(JJ)V", Any)]
pub fn set_usage_threshold_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_threshold = parameters.pop_long()?;
    let _current = parameters.pop_long()?;
    let this_ref = parameters.pop_reference().ok().flatten();
    let is_heap = pool_is_heap(this_ref.as_ref());
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    if is_heap {
        state.heap_pool.write().usage_threshold = new_threshold;
    } else {
        state.metaspace_pool.write().usage_threshold = new_threshold;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::FlatReference;

    #[tokio::test]
    async fn test_get_collection_usage_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let usage = get_collection_usage_0(thread, Parameters::default())
            .await?
            .expect("usage");
        assert_eq!(
            "java/lang/management/MemoryUsage",
            usage.as_object_ref()?.class().name()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_memory_managers_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let managers = get_memory_managers_0(thread, Parameters::default())
            .await?
            .expect("managers");
        let reference = managers.as_reference()?;
        let FlatReference::Array(arr) = &*reference else {
            panic!("expected array");
        };
        assert_eq!(1, arr.len());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_peak_and_reset_usage_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let usage = get_usage_0(thread.clone(), Parameters::default())
            .await?
            .expect("usage");
        let peak = get_peak_usage_0(thread.clone(), Parameters::default())
            .await?
            .expect("peak");
        assert!(
            peak.as_object_ref()?.value("used")?.as_i64()?
                >= usage.as_object_ref()?.value("used")?.as_i64()?
        );
        assert!(reset_peak_usage_0(thread, Parameters::default())?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_thresholds_and_sensors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(
            set_collection_threshold_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(1024)]),
            )?
            .is_none()
        );
        assert!(
            set_usage_threshold_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(4096)]),
            )?
            .is_none()
        );
        assert!(
            set_pool_collection_sensor(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?
            .is_none()
        );
        assert!(
            set_pool_usage_sensor(thread, Parameters::new(vec![Value::Object(None)]))?.is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_non_heap_pool_and_post_gc_collection_usage() -> Result<()> {
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;

        // Trigger a full GC so last_gc_record() is populated for heap collection usage
        let _ = vm.garbage_collector().collect_full();
        let heap_col = get_collection_usage_0(thread.clone(), Parameters::default())
            .await?
            .expect("heap collection usage");
        assert!(!heap_col.is_null());

        // Construct a non-heap MemoryPoolImpl receiver (isHeap = false)
        let pool_cls = thread.class("sun/management/MemoryPoolImpl").await?;
        let mut non_heap = Object::new(pool_cls)?;
        let _ = non_heap.set_value("isHeap", Value::from(false));
        let non_heap_val = Value::from_object(vm.garbage_collector(), non_heap);

        assert_eq!(
            Some(Value::Object(None)),
            get_collection_usage_0(thread.clone(), Parameters::new(vec![non_heap_val.clone()]))
                .await?
        );
        let mgrs =
            get_memory_managers_0(thread.clone(), Parameters::new(vec![non_heap_val.clone()]))
                .await?
                .expect("managers");
        assert!(!mgrs.is_null());

        let peak = get_peak_usage_0(thread.clone(), Parameters::new(vec![non_heap_val.clone()]))
            .await?
            .expect("peak");
        assert!(!peak.is_null());
        let usage = get_usage_0(thread.clone(), Parameters::new(vec![non_heap_val.clone()]))
            .await?
            .expect("usage");
        assert!(!usage.is_null());

        reset_peak_usage_0(thread.clone(), Parameters::new(vec![non_heap_val.clone()]))?;
        set_collection_threshold_0(
            thread.clone(),
            Parameters::new(vec![
                non_heap_val.clone(),
                Value::Long(0),
                Value::Long(2048),
            ]),
        )?;
        set_usage_threshold_0(
            thread.clone(),
            Parameters::new(vec![
                non_heap_val.clone(),
                Value::Long(0),
                Value::Long(8192),
            ]),
        )?;

        let obj_cls = thread.class("java/lang/Object").await?;
        let sensor = Value::from_object(vm.garbage_collector(), Object::new(obj_cls)?);
        set_pool_collection_sensor(
            thread.clone(),
            Parameters::new(vec![non_heap_val.clone(), sensor.clone()]),
        )?;
        set_pool_usage_sensor(thread, Parameters::new(vec![non_heap_val, sensor]))?;
        Ok(())
    }
}
