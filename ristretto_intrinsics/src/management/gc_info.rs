//! Shared implementation for `MemoryImpl`, `MemoryPoolImpl`, `MemoryManagerImpl`,
//! `GarbageCollectorImpl`/`GarbageCollectorExtImpl`, and `GcInfoBuilder`.

use crate::management::state::{
    GC_MANAGER_NAME, HEAP_POOL_NAME, METASPACE_MANAGER_NAME, METASPACE_POOL_NAME, ManagementState,
};
use ristretto_classfile::JAVA_11;
use ristretto_classloader::{FlatReferenceMut, GcObject, Reference, Value};
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Constructs a `java.lang.management.MemoryUsage` enforcing all JDK constructor invariants:
/// `used >= 0`, `committed >= used`, and when `max != -1`: `committed <= max` and `init <= max`.
pub(crate) async fn make_memory_usage<T: Thread + 'static>(
    thread: &Arc<T>,
    init: i64,
    used: i64,
    committed: i64,
    max: i64,
) -> Result<Value> {
    let used = used.max(0);
    let committed = committed.max(used);
    let max = if max < 0 { -1 } else { max.max(committed) };
    let init = if init < 0 {
        -1
    } else if max >= 0 {
        init.min(max)
    } else {
        init
    };
    thread
        .object(
            "java/lang/management/MemoryUsage",
            "JJJJ",
            &[
                Value::Long(init),
                Value::Long(used),
                Value::Long(committed),
                Value::Long(max),
            ],
        )
        .await
}

/// Returns `(init, used, committed, max)` for either the heap pool or metaspace pool.
pub(crate) fn current_pool_snapshot<V: VM + ?Sized>(
    vm: &V,
    is_heap: bool,
) -> Result<(i64, i64, i64, i64)> {
    let state = ManagementState::for_vm(vm)?;
    if is_heap {
        let gc_stats = vm.garbage_collector().statistics()?;
        let used = i64::try_from(gc_stats.bytes_live).unwrap_or(i64::MAX);
        let committed = i64::try_from(gc_stats.committed_heap_bytes)
            .unwrap_or(i64::MAX)
            .max(used);
        let max = if gc_stats.max_heap_bytes == usize::MAX {
            -1
        } else {
            i64::try_from(gc_stats.max_heap_bytes)
                .unwrap_or(i64::MAX)
                .max(committed)
        };
        let mut pool = state.heap_pool.write();
        if used > pool.peak_used {
            pool.peak_used = used;
            pool.peak_committed = committed.max(used);
        }
        Ok((0, used, committed, max))
    } else {
        let used = i64::try_from(vm.metrics().loaded_class_bytes.load(Ordering::Relaxed))
            .unwrap_or(i64::MAX);
        let committed = used;
        let max_metaspace = vm.max_metaspace_bytes();
        let max = if max_metaspace == usize::MAX {
            -1
        } else {
            i64::try_from(max_metaspace)
                .unwrap_or(i64::MAX)
                .max(committed)
        };
        let mut pool = state.metaspace_pool.write();
        if used > pool.peak_used {
            pool.peak_used = used;
            pool.peak_committed = committed.max(used);
        }
        Ok((0, used, committed, max))
    }
}

/// Extracts `isHeap` boolean field from a `sun.management.MemoryPoolImpl` receiver.
pub(crate) fn pool_is_heap(this_ref: Option<&GcObject>) -> bool {
    let Some(obj) = this_ref else {
        return true;
    };
    let Ok(view) = obj.as_object_view() else {
        return true;
    };
    view.value("isHeap")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Constructs a `sun.management.MemoryPoolImpl` instance for the heap or metaspace pool.
async fn make_memory_pool<T: Thread + 'static>(
    thread: &Arc<T>,
    name: &str,
    is_heap: bool,
) -> Result<Value> {
    let name_val = name.to_object(thread.as_ref()).await?;
    let usage_threshold = 0i64; // >= 0 enables usageThresholdSupported
    let collection_threshold = if is_heap { 0i64 } else { -1i64 };
    thread
        .object(
            "sun/management/MemoryPoolImpl",
            "Ljava/lang/String;ZJJ",
            &[
                name_val,
                Value::from(is_heap),
                Value::Long(usage_threshold),
                Value::Long(collection_threshold),
            ],
        )
        .await
}

/// Constructs the primary GC manager (`GarbageCollectorExtImpl` on JDK 11+, `GarbageCollectorImpl`
/// on JDK 8 or when `jdk.management` is absent).
pub(crate) async fn make_gc_manager<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let vm = thread.vm()?;
    let gc_name = GC_MANAGER_NAME.to_object(thread.as_ref()).await?;
    if vm.java_class_file_version() >= &JAVA_11
        && let Ok(ext) = thread
            .object(
                "com/sun/management/internal/GarbageCollectorExtImpl",
                "Ljava/lang/String;",
                std::slice::from_ref(&gc_name),
            )
            .await
    {
        return Ok(ext);
    }
    thread
        .object(
            "sun/management/GarbageCollectorImpl",
            "Ljava/lang/String;",
            &[gc_name],
        )
        .await
}

/// Constructs the non-heap metaspace `MemoryManagerImpl`.
pub(crate) async fn make_metaspace_manager<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let name = METASPACE_MANAGER_NAME.to_object(thread.as_ref()).await?;
    thread
        .object(
            "sun/management/MemoryManagerImpl",
            "Ljava/lang/String;",
            &[name],
        )
        .await
}

/// Builds `[Ljava/lang/management/MemoryPoolMXBean;` with `[Ristretto Heap, Ristretto Metaspace]`.
pub(crate) async fn get_all_memory_pools<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let vm = thread.vm()?;
    let heap = make_memory_pool(thread, HEAP_POOL_NAME, true).await?;
    let metaspace = make_memory_pool(thread, METASPACE_POOL_NAME, false).await?;
    let array_class = thread
        .class("[Ljava/lang/management/MemoryPoolMXBean;")
        .await?;
    let reference = Reference::try_from((array_class, vec![heap, metaspace]))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

/// Builds `[Ljava/lang/management/MemoryManagerMXBean;` with `[Ristretto GC, Ristretto Metaspace Manager]`.
pub(crate) async fn get_all_memory_managers<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = make_gc_manager(thread).await?;
    let metaspace = make_metaspace_manager(thread).await?;
    let array_class = thread
        .class("[Ljava/lang/management/MemoryManagerMXBean;")
        .await?;
    let reference = Reference::try_from((array_class, vec![gc, metaspace]))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

/// Builds the memory pools managed by a `MemoryManagerImpl` (`this`).
pub(crate) async fn get_manager_memory_pools<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this_ref = parameters.pop_reference()?;
    let manager_name = this_ref
        .as_ref()
        .and_then(|o| o.as_object_view().ok())
        .and_then(|v| v.value("name").ok())
        .and_then(|v| v.as_string().ok())
        .unwrap_or_default();
    let vm = thread.vm()?;
    let pools = if manager_name == GC_MANAGER_NAME {
        vec![make_memory_pool(thread, HEAP_POOL_NAME, true).await?]
    } else if manager_name == METASPACE_MANAGER_NAME {
        vec![make_memory_pool(thread, METASPACE_POOL_NAME, false).await?]
    } else {
        Vec::new()
    };
    let array_class = thread
        .class("[Ljava/lang/management/MemoryPoolMXBean;")
        .await?;
    let reference = Reference::try_from((array_class, pools))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

/// Shared implementation for `GcInfoBuilder.getLastGcInfo0` across JDK 8 and JDK 11–25.
pub(crate) async fn get_last_gc_info_0<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    builder_type_sig: &str,
) -> Result<Option<Value>> {
    let usage_after_val = parameters.pop()?;
    let usage_before_val = parameters.pop()?;
    let _ext_types_val = parameters.pop()?;
    let ext_values_val = parameters.pop()?;
    let _num_ext_attrs = parameters.pop_int()?;
    let _gc_val = parameters.pop()?;
    let this_builder = parameters.pop()?;

    let vm = thread.vm()?;
    let Some(record) = vm.garbage_collector().last_gc_record() else {
        return Ok(Some(Value::Object(None)));
    };

    let vm_start = vm.metrics().started_at();
    let start_ms = match (vm_start, record.started_at) {
        (Some(vs), Some(rs)) => {
            i64::try_from(rs.saturating_duration_since(vs).as_millis()).unwrap_or(i64::MAX)
        }
        _ => 0,
    };
    let end_ms = match (vm_start, record.ended_at) {
        (Some(vs), Some(re)) => {
            i64::try_from(re.saturating_duration_since(vs).as_millis()).unwrap_or(i64::MAX)
        }
        _ => start_ms,
    }
    .max(start_ms);

    let max = if record.max_bytes == usize::MAX {
        -1
    } else {
        i64::try_from(record.max_bytes).unwrap_or(i64::MAX)
    };
    let before_usage = make_memory_usage(
        thread,
        0,
        i64::try_from(record.used_before).unwrap_or(i64::MAX),
        i64::try_from(record.committed_before).unwrap_or(i64::MAX),
        max,
    )
    .await?;
    let after_usage = make_memory_usage(
        thread,
        0,
        i64::try_from(record.used_after).unwrap_or(i64::MAX),
        i64::try_from(record.committed_after).unwrap_or(i64::MAX),
        max,
    )
    .await?;

    if let Value::Object(Some(before_obj)) = &usage_before_val {
        let mut guard = before_obj.as_reference_mut()?;
        if let FlatReferenceMut::Array(arr) = &mut guard {
            for idx in 0..arr.len() {
                arr.set(idx, before_usage.clone())?;
            }
        }
    }
    if let Value::Object(Some(after_obj)) = &usage_after_val {
        let mut guard = after_obj.as_reference_mut()?;
        if let FlatReferenceMut::Array(arr) = &mut guard {
            for idx in 0..arr.len() {
                arr.set(idx, after_usage.clone())?;
            }
        }
    }

    let ctor_descriptor = format!(
        "{builder_type_sig}JJJ[Ljava/lang/management/MemoryUsage;[Ljava/lang/management/MemoryUsage;[Ljava/lang/Object;"
    );
    let gc_id = i64::try_from(record.id).unwrap_or(i64::MAX);
    let gc_info = thread
        .object(
            "com/sun/management/GcInfo",
            &ctor_descriptor,
            &[
                this_builder,
                Value::Long(gc_id),
                Value::Long(start_ms),
                Value::Long(end_ms),
                usage_before_val,
                usage_after_val,
                ext_values_val,
            ],
        )
        .await?;
    Ok(Some(gc_info))
}

/// Shared implementation for `setNotificationEnabled(GarbageCollectorMXBean, boolean)`.
pub(crate) fn set_gc_notification_enabled<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = parameters.pop_bool()?;
    let _ = parameters.pop_reference(); // gc bean
    let _ = parameters.pop_reference(); // receiver `this`
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    state
        .gc_notifications_enabled
        .store(enabled, Ordering::Relaxed);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
    use ristretto_gc::GarbageCollector;
    use ristretto_vm::{ConfigurationBuilder, Thread as VmThread, VM as RistrettoVm};
    use std::path::PathBuf;

    async fn bounded_thread() -> Result<(Arc<RistrettoVm>, Arc<VmThread>)> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_path = cargo_manifest.join("..").join("classes");
        let class_path = ClassPath::from(&[classes_path]);
        let gc_config = ristretto_gc::ConfigurationBuilder::new()
            .threads(1)
            .max_heap_bytes(64 * 1024 * 1024)
            .build();
        let garbage_collector = GarbageCollector::with_config(gc_config);
        let configuration = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(garbage_collector)
            .max_metaspace_size(64 * 1024 * 1024)
            .batch_compilation(false)
            .build()?;
        let vm = RistrettoVm::new(configuration).await?;
        let thread = if let Some(handle) = VM::thread_handles(vm.as_ref()).get(&1).await {
            handle.thread.clone()
        } else {
            let weak_vm = Arc::downgrade(&vm);
            VmThread::new(&weak_vm, 3)
        };
        Ok((vm, thread))
    }

    #[tokio::test]
    async fn test_make_memory_usage_invariants() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let u1 = make_memory_usage(&thread, -5, -10, 100, -1).await?;
        assert!(!u1.is_null());
        let u2 = make_memory_usage(&thread, 500, 10, 50, 100).await?;
        assert!(!u2.is_null());
        let u3 = make_memory_usage(&thread, 10, 20, 30, -1).await?;
        assert!(!u3.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_current_pool_snapshot_bounded_and_unbounded() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let state = ManagementState::for_vm(vm.as_ref())?;
        state.heap_pool.write().peak_used = -1;
        state.metaspace_pool.write().peak_used = -1;
        let (_init, used, committed, max) = current_pool_snapshot(vm.as_ref(), true)?;
        assert!(used >= 0);
        assert!(committed >= used);
        assert_eq!(max, -1);

        let (_init, m_used, m_comm, m_max) = current_pool_snapshot(vm.as_ref(), false)?;
        assert!(m_used >= 0);
        assert_eq!(m_comm, m_used);
        assert_eq!(m_max, -1);

        let (bvm, _bthread) = bounded_thread().await?;
        let bstate = ManagementState::for_vm(bvm.as_ref())?;
        bstate.heap_pool.write().peak_used = -1;
        bstate.metaspace_pool.write().peak_used = -1;
        let (_bi, _bu, _bc, bmax) = current_pool_snapshot(bvm.as_ref(), true)?;
        assert!(bmax > 0);
        let (_mi, _mu, _mc, meta_max) = current_pool_snapshot(bvm.as_ref(), false)?;
        assert!(meta_max > 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_pool_is_heap_and_managers() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert!(pool_is_heap(None));

        let byte_arr =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![1i8, 2i8]))
                .await?;
        let Value::Object(Some(arr_obj)) = &byte_arr else {
            return Ok(());
        };
        assert!(pool_is_heap(Some(arr_obj)));

        let heap_pool = make_memory_pool(&thread, HEAP_POOL_NAME, true).await?;
        if let Value::Object(Some(obj)) = &heap_pool {
            assert!(pool_is_heap(Some(obj)));
        }
        let meta_pool = make_memory_pool(&thread, METASPACE_POOL_NAME, false).await?;
        if let Value::Object(Some(obj)) = &meta_pool {
            assert!(!pool_is_heap(Some(obj)));
        }

        let all_pools = get_all_memory_pools(&thread).await?;
        assert!(!all_pools.is_null());
        let all_mgrs = get_all_memory_managers(&thread).await?;
        assert!(!all_mgrs.is_null());

        let gc_mgr = make_gc_manager(&thread).await?;
        let gc_pools = get_manager_memory_pools(&thread, Parameters::new(vec![gc_mgr])).await?;
        assert!(gc_pools.is_some());

        let meta_mgr = make_metaspace_manager(&thread).await?;
        let meta_pools = get_manager_memory_pools(&thread, Parameters::new(vec![meta_mgr])).await?;
        assert!(meta_pools.is_some());

        let empty_pools =
            get_manager_memory_pools(&thread, Parameters::new(vec![Value::Object(None)])).await?;
        assert!(empty_pools.is_some());

        let _ = set_gc_notification_enabled(
            &thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::from(true),
            ]),
        )?;
        assert!(ManagementState::for_vm(vm.as_ref())?.gc_notifications_enabled());
        Ok(())
    }

    #[tokio::test]
    async fn test_make_gc_manager_java8() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let gc_mgr = make_gc_manager(&thread).await?;
        assert!(!gc_mgr.is_null());
        Ok(())
    }

    async fn run_last_gc_info_case(vm: &Arc<RistrettoVm>, thread: &Arc<VmThread>) -> Result<()> {
        let gc_mgr = make_gc_manager(thread).await?;
        let pool_name = HEAP_POOL_NAME.to_object(thread.as_ref()).await?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let pool_names = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, vec![pool_name]))?,
        )
        .await?;
        let builder = thread
            .object(
                "com/sun/management/internal/GcInfoBuilder",
                "Ljava/lang/management/GarbageCollectorMXBean;[Ljava/lang/String;",
                &[gc_mgr.clone(), pool_names],
            )
            .await?;
        let mu_arr_cls = thread.class("[Ljava/lang/management/MemoryUsage;").await?;
        let before_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((mu_arr_cls.clone(), vec![Value::Object(None)]))?,
        )
        .await?;
        let after_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((mu_arr_cls, vec![Value::Object(None)]))?,
        )
        .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let ext_vals = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_cls, Vec::<Value>::new()))?,
        )
        .await?;
        let ext_types =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(Vec::<u16>::new()))
                .await?;

        let sig = "Lcom/sun/management/internal/GcInfoBuilder;";
        let params = Parameters::new(vec![
            builder,
            gc_mgr,
            Value::Int(0),
            ext_vals,
            ext_types,
            before_arr,
            after_arr,
        ]);
        let info = get_last_gc_info_0(thread, params, sig).await?;
        assert!(info.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_last_gc_info_none_and_after_gc() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        // Before GC runs (or if none recorded yet), verify call succeeds.
        run_last_gc_info_case(&vm, &thread).await?;
        // Trigger a full GC and verify a populated GcInfo is built.
        vm.garbage_collector().collect_full()?;
        run_last_gc_info_case(&vm, &thread).await?;

        // Bounded heap exercises finite `record.max_bytes` branch.
        let (bvm, bthread) = bounded_thread().await?;
        bvm.garbage_collector().collect_full()?;
        run_last_gc_info_case(&bvm, &bthread).await?;
        Ok(())
    }
}
