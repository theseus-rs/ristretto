use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
#[cfg(not(target_family = "wasm"))]
use std::cmp::min;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_family = "wasm"))]
use sysinfo::{MemoryRefreshKind, System};

#[derive(Default)]
struct RuntimeTraceState {
    trace_instructions: AtomicBool,
    trace_method_calls: AtomicBool,
}

impl RuntimeTraceState {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }
}

#[intrinsic_method("java/lang/Runtime.availableProcessors()I", Any)]
pub fn available_processors<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let cpus = System::physical_core_count().unwrap_or(1);
        let cpus = i32::try_from(cpus)?;
        Ok(Some(Value::Int(cpus)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::Int(1)))
    }
}

#[intrinsic_method("java/lang/Runtime.freeMemory()J", Any)]
pub fn free_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let mut sys = System::new()
            .map_err(|error| ristretto_types::Error::InternalError(error.to_string()))?;
        sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let free_memory = sys.total_memory().saturating_sub(sys.used_memory());
        let free_memory = min(free_memory, u64::try_from(i64::MAX)?);
        let free_memory = i64::try_from(free_memory)?;
        Ok(Some(Value::Long(free_memory)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::Long(0)))
    }
}

#[intrinsic_method("java/lang/Runtime.gc()V", Any)]
pub async fn gc<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    thread
        .vm()?
        .garbage_collector()
        .collect_full_async()
        .await?;
    Ok(None)
}

#[intrinsic_method("java/lang/Runtime.maxMemory()J", Any)]
pub fn max_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        // Bootstrap queries this value; avoid collecting unrelated CPU and process information.
        let mut sys = System::new()
            .map_err(|error| ristretto_types::Error::InternalError(error.to_string()))?;
        sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let total_memory = min(sys.total_memory(), u64::try_from(i64::MAX)?);
        let total_memory = i64::try_from(total_memory)?;
        Ok(Some(Value::Long(total_memory)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::Long(i64::MAX)))
    }
}

#[intrinsic_method("java/lang/Runtime.runFinalization0()V", LessThanOrEqual(JAVA_8))]
pub async fn run_finalization_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if thread.vm()?.finalization_enabled() {
        thread
            .invoke(
                "java/lang/ref/Finalizer",
                "runFinalization()V",
                &[] as &[Value],
            )
            .await?;
    }
    Ok(None)
}

#[intrinsic_method("java/lang/Runtime.traceInstructions(Z)V", LessThanOrEqual(JAVA_8))]
pub fn trace_instructions<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let vm = thread.vm()?;
    RuntimeTraceState::for_vm(&*vm)?
        .trace_instructions
        .store(on, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("java/lang/Runtime.traceMethodCalls(Z)V", LessThanOrEqual(JAVA_8))]
pub fn trace_method_calls<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let vm = thread.vm()?;
    RuntimeTraceState::for_vm(&*vm)?
        .trace_method_calls
        .store(on, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("java/lang/Runtime.totalMemory()J", Any)]
pub fn total_memory<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let mut sys = System::new()
            .map_err(|error| ristretto_types::Error::InternalError(error.to_string()))?;
        sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let total_memory = min(sys.total_memory(), u64::try_from(i64::MAX)?);
        let total_memory = i64::try_from(total_memory)?;
        Ok(Some(Value::Long(total_memory)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::Long(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_available_processors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = available_processors(thread, Parameters::default())?;
        let available_processors = result.unwrap_or(Value::Int(0)).as_i32()?;
        assert!(available_processors >= 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_memory(thread, Parameters::default())?;
        let free_memory = result.unwrap_or(Value::Long(0)).as_i64()?;
        #[cfg(not(target_family = "wasm"))]
        assert!(free_memory >= 1);
        #[cfg(target_family = "wasm")]
        assert_eq!(free_memory, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_gc() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let collector = vm.garbage_collector();
        let target = ristretto_gc::Gc::try_new(collector, 42i32)?;
        let phantom = ristretto_gc::GcWeak::new(&target, ristretto_gc::ReferenceKind::Phantom, 0);
        assert!(phantom.refers_to(&target));
        drop(target);
        let result = gc(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        assert!(phantom.is_cleared());
        Ok(())
    }

    #[tokio::test]
    async fn test_max_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = max_memory(thread, Parameters::default())?;
        let max_memory = result.unwrap_or(Value::Long(0)).as_i64()?;
        assert!(max_memory >= 1);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_run_finalization_0() {
        let result: Result<()> = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("runtime");
                runtime.block_on(async {
                    let (vm, _thread) = crate::test::java8_thread().await.expect("thread");
                    let result = vm
                        .invoke("java.lang.System", "runFinalization()V", &[] as &[Value])
                        .await?;
                    assert_eq!(result, None);
                    Ok(())
                })
            })
            .expect("spawn thread")
            .join()
            .expect("join thread");
        assert!(result.is_ok(), "runFinalization failed: {result:?}");
    }

    #[tokio::test]
    async fn test_trace_instructions() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let result = trace_instructions(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        assert_eq!(result, None);
        assert!(
            RuntimeTraceState::for_vm(&*vm)?
                .trace_instructions
                .load(Ordering::Acquire)
        );
        let result = trace_instructions(thread, Parameters::new(vec![Value::from(false)]))?;
        assert_eq!(result, None);
        assert!(
            !RuntimeTraceState::for_vm(&*vm)?
                .trace_instructions
                .load(Ordering::Acquire)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_trace_method_calls() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let result = trace_method_calls(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        assert_eq!(result, None);
        assert!(
            RuntimeTraceState::for_vm(&*vm)?
                .trace_method_calls
                .load(Ordering::Acquire)
        );
        let result = trace_method_calls(thread, Parameters::new(vec![Value::from(false)]))?;
        assert_eq!(result, None);
        assert!(
            !RuntimeTraceState::for_vm(&*vm)?
                .trace_method_calls
                .load(Ordering::Acquire)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_total_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = total_memory(thread, Parameters::default())?;
        let total_memory = result.unwrap_or(Value::Long(0)).as_i64()?;
        #[cfg(not(target_family = "wasm"))]
        assert!(total_memory >= 1);
        #[cfg(target_family = "wasm")]
        assert_eq!(total_memory, 0);
        Ok(())
    }
}
