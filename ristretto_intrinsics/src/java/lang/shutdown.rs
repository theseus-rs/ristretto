use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::VM;
use ristretto_types::{Error, Parameters, Result, Thread, VmExitState};
use std::sync::Arc;

#[intrinsic_method("java/lang/Shutdown.beforeHalt()V", Any)]
pub fn before_halt<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/lang/Shutdown.halt0(I)V", Any)]
pub async fn halt_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let code = parameters.pop_int()?;
    let vm = thread.vm()?;
    crate::sandbox::check_exit(vm.as_ref(), code)?;
    let exit_code = VmExitState::for_vm(&*vm)?.record_exit_from(code, thread.id());

    // Abort all other VM threads immediately so halted code cannot continue running.
    #[cfg(not(target_family = "wasm"))]
    {
        let current_id = thread.id();
        let mut join_handles = Vec::new();
        {
            let mut handles = vm.thread_handles().write().await;
            let ids: Vec<u64> = handles
                .keys()
                .copied()
                .filter(|id| *id != current_id)
                .collect();
            for id in ids {
                if let Some(mut handle) = handles.remove(&id) {
                    handle.abort();
                    if let Some(join_handle) = handle.join_handle.take() {
                        join_handles.push(join_handle);
                    }
                }
            }
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
        for join_handle in join_handles {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(remaining, join_handle).await;
        }
    }

    Err(Error::Exit(exit_code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_before_halt() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = before_halt(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_halt_0_aborts_other_threads_and_exits() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        #[cfg(target_family = "wasm")]
        let _ = &vm;
        #[cfg(not(target_family = "wasm"))]
        {
            let other_id = vm.next_thread_id()?;
            let other_thread = vm.create_thread(other_id)?;
            let join_handle = tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            });
            let mut handle = ristretto_types::handles::ThreadHandle::from(other_thread);
            handle.abort_handle = Some(join_handle.abort_handle());
            handle.join_handle = Some(join_handle);
            vm.thread_handles().insert(other_id, handle).await?;
        }
        let result = halt_0(thread, Parameters::new(vec![Value::Int(7)])).await;
        assert!(matches!(result, Err(Error::Exit(7))));
        Ok(())
    }
}
