use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
#[cfg(not(target_family = "wasm"))]
use std::cmp::min;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
#[cfg(not(target_family = "wasm"))]
use sysinfo::{MemoryRefreshKind, System};

static AVAILABLE_PROCESSORS: OnceLock<i32> = OnceLock::new();

/// Returns the cached logical/physical processor count matching `Runtime.availableProcessors()`.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "Host targets validate processor count conversion into i32"
    )
)]
pub(crate) fn available_processors_count() -> Result<i32> {
    if let Some(&cpus) = AVAILABLE_PROCESSORS.get() {
        return Ok(cpus);
    }
    #[cfg(not(target_family = "wasm"))]
    let cpus = {
        let count = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        i32::try_from(count)?
    };
    #[cfg(target_family = "wasm")]
    let cpus = 1;
    Ok(*AVAILABLE_PROCESSORS.get_or_init(|| cpus))
}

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
    Ok(Some(Value::Int(available_processors_count()?)))
}

fn clamp_i64(bytes: usize) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

#[intrinsic_method("java/lang/Runtime.freeMemory()J", Any)]
pub fn free_memory<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let max_heap = gc.max_heap_bytes();
    if max_heap != usize::MAX {
        let used = gc.managed_bytes().min(max_heap);
        let total = gc
            .committed_heap_bytes()
            .max(gc.initial_heap_bytes())
            .max(used)
            .min(max_heap);
        let free = total.saturating_sub(used);
        return Ok(Some(Value::Long(clamp_i64(free))));
    }
    let initial = gc.initial_heap_bytes();
    if initial > 0 {
        let used = gc.managed_bytes();
        let total = gc.committed_heap_bytes().max(initial).max(used);
        let free = total.saturating_sub(used);
        return Ok(Some(Value::Long(clamp_i64(free))));
    }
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
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let max_heap = vm.garbage_collector().max_heap_bytes();
    if max_heap != usize::MAX {
        return Ok(Some(Value::Long(clamp_i64(max_heap))));
    }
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
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let max_heap = gc.max_heap_bytes();
    if max_heap != usize::MAX {
        let used = gc.managed_bytes().min(max_heap);
        let total = gc
            .committed_heap_bytes()
            .max(gc.initial_heap_bytes())
            .max(used)
            .min(max_heap);
        return Ok(Some(Value::Long(clamp_i64(total))));
    }
    let initial = gc.initial_heap_bytes();
    if initial > 0 {
        let used = gc.managed_bytes();
        let total = gc.committed_heap_bytes().max(initial).max(used);
        return Ok(Some(Value::Long(clamp_i64(total))));
    }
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

    #[tokio::test]
    async fn test_bounded_heap_memory_reporting() -> Result<()> {
        let max_bytes: usize = 32 * 1024 * 1024;
        let initial_bytes: usize = 8 * 1024 * 1024;
        let configuration = ristretto_vm::ConfigurationBuilder::new()
            .max_heap_size(max_bytes)
            .initial_heap_size(initial_bytes)
            .interpreted(true)
            .build()?;
        let vm = ristretto_vm::VM::new(configuration).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);

        let max_val = max_memory(thread.clone(), Parameters::default())?
            .expect("maxMemory")
            .as_i64()?;
        let total_val = total_memory(thread.clone(), Parameters::default())?
            .expect("totalMemory")
            .as_i64()?;
        let free_val = free_memory(thread, Parameters::default())?
            .expect("freeMemory")
            .as_i64()?;

        assert_eq!(max_val, i64::try_from(max_bytes)?);
        assert!(total_val >= i64::try_from(initial_bytes)?);
        assert!(total_val <= max_val);
        assert!(free_val >= 0);
        assert!(free_val <= total_val);
        Ok(())
    }

    #[tokio::test]
    async fn test_initial_only_heap_memory_reporting() -> Result<()> {
        let initial_bytes: usize = 8 * 1024 * 1024;
        let configuration = ristretto_vm::ConfigurationBuilder::new()
            .initial_heap_size(initial_bytes)
            .interpreted(true)
            .build()?;
        let vm = ristretto_vm::VM::new(configuration).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);

        let total_val = total_memory(thread.clone(), Parameters::default())?
            .expect("totalMemory")
            .as_i64()?;
        let free_val = free_memory(thread, Parameters::default())?
            .expect("freeMemory")
            .as_i64()?;
        assert!(total_val >= i64::try_from(initial_bytes)?);
        assert!(free_val >= 0);
        assert!(free_val <= total_val);
        Ok(())
    }
}
