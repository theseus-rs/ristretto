use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/management/ThreadImpl.dumpThreads0([JZZI)[Ljava/lang/management/ThreadInfo;",
    Any
)]
pub fn dump_threads_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _max_depth = parameters.pop_int()?;
    let _locked_synchronizers = parameters.pop_bool()?;
    let _locked_monitors = parameters.pop_bool()?;
    let _ids = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.dumpThreads0([JZZI)[Ljava/lang/management/ThreadInfo;"
            .to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/management/ThreadImpl.findDeadlockedThreads0()[Ljava/lang/Thread;",
    Any
)]
pub fn find_deadlocked_threads_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/management/ThreadImpl.findMonitorDeadlockedThreads0()[Ljava/lang/Thread;",
    Any
)]
pub fn find_monitor_deadlocked_threads_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadAllocatedMemory0(J)J", Any)]
pub fn get_thread_allocated_memory_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _id = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadAllocatedMemory0(J)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadAllocatedMemory1([J[J)V", Any)]
pub fn get_thread_allocated_memory_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _result = parameters.pop_reference()?;
    let _ids = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadAllocatedMemory1([J[J)V".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/management/ThreadImpl.getThreadInfo1([JI[Ljava/lang/management/ThreadInfo;)V",
    Any
)]
pub async fn get_thread_info_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let result_ref = parameters.pop_reference()?;
    let _max_depth = parameters.pop_int()?;
    let ids_ref = parameters.pop_reference()?;

    let (Some(ids_ref), Some(result_ref)) = (ids_ref, result_ref) else {
        return Ok(None);
    };

    let ids: Vec<i64> = {
        let guard = ids_ref.as_reference()?;
        guard.as_long_vec_ref()?.to_vec()
    };

    let vm = thread.vm()?;
    let mut thread_objects: Vec<(i64, Value)> = Vec::new();
    {
        let handles = vm.thread_handles().read().await;
        for (id, handle) in handles.iter() {
            let java_thread = handle.thread.carrier_object().await;
            if !java_thread.is_null() {
                let tid = i64::try_from(*id).unwrap_or(0);
                thread_objects.push((tid, java_thread));
            }
        }
    }
    let self_tid = i64::try_from(thread.id()).unwrap_or(0);
    if !thread_objects.iter().any(|(tid, _)| *tid == self_tid) {
        let self_obj = thread.carrier_object().await;
        if !self_obj.is_null() {
            thread_objects.push((self_tid, self_obj));
        }
    }

    let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
    let empty_stack_ref = Reference::try_from((ste_array_class, Vec::<Value>::new()))?;
    let empty_stack = Value::try_new_object_async(vm.garbage_collector(), empty_stack_ref).await?;

    let mut infos = Vec::with_capacity(ids.len());
    for id in ids {
        let matched = thread_objects
            .iter()
            .find(|(tid, _)| *tid == id)
            .map(|(_, obj)| obj.clone());
        if let Some(java_thread) = matched {
            // JVMTI_THREAD_STATE_ALIVE (0x0001) | JVMTI_THREAD_STATE_RUNNABLE (0x0004) = 5
            let info = thread
                .object(
                    "java.lang.management.ThreadInfo",
                    "Ljava/lang/Thread;ILjava/lang/Object;Ljava/lang/Thread;JJJJ[Ljava/lang/StackTraceElement;",
                    &[
                        java_thread,
                        Value::Int(5),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Long(0),
                        Value::Long(0),
                        Value::Long(0),
                        Value::Long(0),
                        empty_stack.clone(),
                    ],
                )
                .await?;
            infos.push(info);
        } else {
            infos.push(Value::Object(None));
        }
    }

    let mut guard = result_ref.as_reference_mut()?;
    if let ristretto_classloader::FlatReferenceMut::Array(object_array) = &mut guard {
        let limit = object_array.len().min(infos.len());
        for (idx, info) in infos.into_iter().take(limit).enumerate() {
            object_array.set(idx, info)?;
        }
    }

    Ok(None)
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadTotalCpuTime0(J)J", Any)]
pub fn get_thread_total_cpu_time_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _id = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadTotalCpuTime0(J)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadTotalCpuTime1([J[J)V", Any)]
pub fn get_thread_total_cpu_time_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _result = parameters.pop_reference()?;
    let _ids = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadTotalCpuTime1([J[J)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadUserCpuTime0(J)J", Any)]
pub fn get_thread_user_cpu_time_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _id = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadUserCpuTime0(J)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.getThreadUserCpuTime1([J[J)V", Any)]
pub fn get_thread_user_cpu_time_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _result = parameters.pop_reference()?;
    let _ids = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getThreadUserCpuTime1([J[J)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.getThreads()[Ljava/lang/Thread;", Any)]
pub async fn get_threads<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let mut threads: Vec<Value> = Vec::new();
    {
        let handles = vm.thread_handles().read().await;
        for handle in handles.values() {
            let java_thread = handle.thread.carrier_object().await;
            if !java_thread.is_null() {
                threads.push(java_thread);
            }
        }
    }
    if threads.is_empty() {
        let self_obj = thread.carrier_object().await;
        if !self_obj.is_null() {
            threads.push(self_obj);
        }
    }
    let array_class = thread.class("[Ljava/lang/Thread;").await?;
    let reference = Reference::try_from((array_class, threads))?;
    let value = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(value))
}

#[intrinsic_method("sun/management/ThreadImpl.getTotalThreadAllocatedMemory()J", Any)]
pub fn get_total_thread_allocated_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.getTotalThreadAllocatedMemory()J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.resetContentionTimes0(J)V", Any)]
pub fn reset_contention_times_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _tid = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.resetContentionTimes0(J)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.resetPeakThreadCount0()V", Any)]
pub fn reset_peak_thread_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.resetPeakThreadCount0()V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.setThreadAllocatedMemoryEnabled0(Z)V", Any)]
pub fn set_thread_allocated_memory_enabled_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enable = parameters.pop_bool()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.setThreadAllocatedMemoryEnabled0(Z)V".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/management/ThreadImpl.setThreadContentionMonitoringEnabled0(Z)V",
    Any
)]
pub fn set_thread_contention_monitoring_enabled_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enable = parameters.pop_bool()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.setThreadContentionMonitoringEnabled0(Z)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/management/ThreadImpl.setThreadCpuTimeEnabled0(Z)V", Any)]
pub fn set_thread_cpu_time_enabled_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enable = parameters.pop_bool()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun.management.ThreadImpl.setThreadCpuTimeEnabled0(Z)V".to_string(),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_dump_threads_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = dump_threads_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::from(false),
                Value::from(false),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.dumpThreads0([JZZI)[Ljava/lang/management/ThreadInfo;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_find_deadlocked_threads_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = find_deadlocked_threads_0(thread, Parameters::default()).expect("ok");
        assert_eq!(Some(Value::Object(None)), result);
    }

    #[tokio::test]
    async fn test_find_monitor_deadlocked_threads_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = find_monitor_deadlocked_threads_0(thread, Parameters::default()).expect("ok");
        assert_eq!(Some(Value::Object(None)), result);
    }

    #[tokio::test]
    async fn test_get_thread_allocated_memory_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_allocated_memory_0(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun.management.ThreadImpl.getThreadAllocatedMemory0(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_thread_allocated_memory_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_allocated_memory_1(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.getThreadAllocatedMemory1([J[J)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_thread_info_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_info_1(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
            ]),
        )
        .await
        .expect("ok");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn test_get_thread_total_cpu_time_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_total_cpu_time_0(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun.management.ThreadImpl.getThreadTotalCpuTime0(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_thread_total_cpu_time_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_total_cpu_time_1(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.getThreadTotalCpuTime1([J[J)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_thread_user_cpu_time_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_user_cpu_time_0(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun.management.ThreadImpl.getThreadUserCpuTime0(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_thread_user_cpu_time_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_thread_user_cpu_time_1(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.getThreadUserCpuTime1([J[J)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_threads() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_threads(thread, Parameters::default())
            .await
            .expect("ok")
            .expect("threads array");
        let guard = result.as_reference().expect("reference");
        let (class, _elements) = guard.as_class_vec_ref().expect("class array");
        assert_eq!("[Ljava/lang/Thread;", class.name());
    }

    #[tokio::test]
    async fn test_get_total_thread_allocated_memory() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_total_thread_allocated_memory(thread, Parameters::default());
        assert_eq!(
            "sun.management.ThreadImpl.getTotalThreadAllocatedMemory()J",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_reset_contention_times_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = reset_contention_times_0(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun.management.ThreadImpl.resetContentionTimes0(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_reset_peak_thread_count_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = reset_peak_thread_count_0(thread, Parameters::default());
        assert_eq!(
            "sun.management.ThreadImpl.resetPeakThreadCount0()V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_set_thread_allocated_memory_enabled_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_thread_allocated_memory_enabled_0(
            thread,
            Parameters::new(vec![Value::from(false)]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.setThreadAllocatedMemoryEnabled0(Z)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_set_thread_contention_monitoring_enabled_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_thread_contention_monitoring_enabled_0(
            thread,
            Parameters::new(vec![Value::from(false)]),
        );
        assert_eq!(
            "sun.management.ThreadImpl.setThreadContentionMonitoringEnabled0(Z)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_set_thread_cpu_time_enabled_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            set_thread_cpu_time_enabled_0(thread, Parameters::new(vec![Value::from(false)]));
        assert_eq!(
            "sun.management.ThreadImpl.setThreadCpuTimeEnabled0(Z)V",
            result.unwrap_err().to_string()
        );
    }
}
