use crate::java::lang::thread::{ThreadState, clear_thread_interrupted_flag, set_thread_status};
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, FlatReference, GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{
    CloneNotSupportedException, IllegalArgumentException, InterruptedException,
};
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use std::time::Duration;

/// Zero-refcount fast path for `java/lang/Object.<init>()V` when finalization is disabled or the
/// receiver's linked class has no non-empty finalizer.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn init_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(object))] = args else {
        return Ok(None);
    };
    if !thread.finalization_enabled() || object.has_finalizer_fast() == Some(false) {
        return Ok(Some(BorrowedReturn::Void));
    }
    Ok(None)
}

/// Register finalizable instances when Object's constructor successfully completes.
/// A subclass constructor may subsequently fail; that does not undo finalizability.
#[intrinsic_method("java/lang/Object.<init>()V", Any, fast_sync = init_fast)]
pub async fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    register_finalizer(&thread, &value).await?;
    Ok(None)
}

async fn register_finalizer<T: Thread + 'static>(thread: &Arc<T>, value: &Value) -> Result<()> {
    if !thread.finalization_enabled() {
        return Ok(());
    }
    let class = value.as_object_ref()?.class().clone();
    let has_finalizer = class
        .has_finalizer_fast()
        .unwrap_or_else(|| class.instance_layout().is_ok_and(|l| l.has_finalizer));
    if has_finalizer {
        thread
            .invoke(
                "java/lang/ref/Finalizer",
                "register(Ljava/lang/Object;)V",
                std::slice::from_ref(value),
            )
            .await?;
    }
    Ok(())
}

/// Helper to get a stable identifier for an object to use as a monitor key.
#[must_use]
pub fn get_monitor_id(reference: &GcObject) -> Option<i64> {
    let id = reference.as_handle_i64();
    (id != 0).then_some(id)
}

/// Zero-refcount fast path for `java/lang/Object.clone()` on arrays and linked non-finalizable
/// `Cloneable` instances, bypassing async dispatch and `Cloneable` class resolution.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn clone_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(object))] = args else {
        return Ok(None);
    };
    let finalization_enabled = thread.finalization_enabled();
    Ok(object
        .try_clone_fast(finalization_enabled)
        .map(BorrowedReturn::Object))
}

/// Intrinsic methods for `java/lang/Object.clone()`.
///
/// # References
///
/// - [java.lang.Object.clone()](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/Object.html#clone())
#[intrinsic_method("java/lang/Object.clone()Ljava/lang/Object;", Any, fast_sync = clone_fast)]
pub async fn clone<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(InternalError(
            "clone() called on non-reference value".to_string(),
        ));
    };

    let object_class = match reference.as_reference()? {
        FlatReference::Object(object) => Some(object.class().clone()),
        _ => None,
    };
    if let Some(object_class) = &object_class {
        let cloneable_class = thread.class("java.lang.Cloneable").await?;
        if !cloneable_class
            .is_assignable_from(&thread, object_class)
            .await?
        {
            return Err(CloneNotSupportedException(
                [
                    "class ",
                    object_class.name(),
                    " does not implement Cloneable",
                ]
                .concat(),
            )
            .into());
        }
    }
    let cloned = reference.try_clone_async().await?;
    let value = Value::Object(Some(cloned));
    if object_class.is_some() {
        register_finalizer(&thread, &value).await?;
    }
    Ok(Some(value))
}

/// Zero-refcount fast path for `java/lang/Object.getClass()` when the receiver's
/// `java.lang.Class` mirror has already been materialized.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn get_class_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(object))] = args else {
        return Ok(None);
    };
    let tid = object.type_id();
    if tid <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY {
        Ok(thread.vm()?.cached_primitive_array_mirror_return(tid))
    } else {
        Ok(object.cached_class_mirror_return())
    }
}

#[intrinsic_method(
    "java/lang/Object.getClass()Ljava/lang/Class;",
    Any,
    fast_sync = get_class_fast
)]
pub async fn get_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(object) = parameters.pop_reference()? else {
        return Err(InternalError("no object reference defined".to_string()));
    };
    let tid = object.type_id();
    let object = Value::Object(Some(object));
    let class = ristretto_types::method_resolution::receiver_class(&*thread, &object).await?;
    let class = class.to_object(&thread).await?;
    if tid <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY
        && let Value::Object(Some(mirror)) = &class
    {
        thread.vm()?.cache_primitive_array_mirror(tid, mirror);
    }
    Ok(Some(class))
}

/// Zero-refcount fast path for `java/lang/Object.hashCode()I`.
///
/// # Errors
/// Never returns an error; delegates malformed argument lists to `hash_code`.
pub fn hash_code_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(reference))] = args else {
        return Ok(None);
    };
    let hash_code = u64::from_ne_bytes(reference.identity().to_i64().to_ne_bytes());
    #[expect(clippy::cast_possible_truncation)]
    let hash_code = (hash_code ^ (hash_code >> 32)) as u32;
    let hash_code: i32 = zerocopy::transmute!(hash_code);
    Ok(Some(BorrowedReturn::Int(hash_code)))
}

#[intrinsic_method("java/lang/Object.hashCode()I", Any, fast_sync = hash_code_fast)]
pub fn hash_code<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(InternalError("no object reference defined".to_string()));
    };
    let hash_code = u64::from_ne_bytes(reference.identity().to_i64().to_ne_bytes());
    #[expect(clippy::cast_possible_truncation)]
    let hash_code = (hash_code ^ (hash_code >> 32)) as u32;
    let hash_code: i32 = zerocopy::transmute!(hash_code);

    Ok(Some(Value::Int(hash_code)))
}

/// Zero-refcount fast path for `java/lang/Object.notify()V`.
///
/// # Errors
/// Returns an error if the current thread does not own the monitor.
pub fn notify_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(reference))] = *args else {
        return Ok(None);
    };
    let id = reference.identity().to_i64();
    if id != 0 {
        if let Some(reg) = thread.monitor_registry() {
            reg.monitor(id).notify(thread.logical_thread_id())?;
        } else {
            let vm = thread.vm()?;
            vm.monitor_registry()
                .monitor(id)
                .notify(thread.logical_thread_id())?;
        }
    }
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method("java/lang/Object.notify()V", Any, fast_sync = notify_fast)]
pub fn notify<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(InternalError(
            "notify() called on null reference".to_string(),
        ));
    };

    if let Some(id) = get_monitor_id(&reference) {
        if let Some(reg) = thread.monitor_registry() {
            reg.monitor(id).notify(thread.logical_thread_id())?;
        } else {
            let vm = thread.vm()?;
            vm.monitor_registry()
                .monitor(id)
                .notify(thread.logical_thread_id())?;
        }
    }

    Ok(None)
}

/// Zero-refcount fast path for `java/lang/Object.notifyAll()V`.
///
/// # Errors
/// Returns an error if the current thread does not own the monitor.
pub fn notify_all_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(reference))] = *args else {
        return Ok(None);
    };
    let id = reference.identity().to_i64();
    if id != 0 {
        if let Some(reg) = thread.monitor_registry() {
            reg.monitor(id).notify_all(thread.logical_thread_id())?;
        } else {
            let vm = thread.vm()?;
            vm.monitor_registry()
                .monitor(id)
                .notify_all(thread.logical_thread_id())?;
        }
    }
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method("java/lang/Object.notifyAll()V", Any, fast_sync = notify_all_fast)]
pub fn notify_all<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(InternalError(
            "notifyAll() called on null reference".to_string(),
        ));
    };

    if let Some(id) = get_monitor_id(&reference) {
        if let Some(reg) = thread.monitor_registry() {
            reg.monitor(id).notify_all(thread.logical_thread_id())?;
        } else {
            let vm = thread.vm()?;
            vm.monitor_registry()
                .monitor(id)
                .notify_all(thread.logical_thread_id())?;
        }
    }

    Ok(None)
}

#[intrinsic_method("java/lang/Object.registerNatives()V", LessThanOrEqual(JAVA_11))]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/lang/Object.wait(J)V", LessThanOrEqual(JAVA_17))]
pub async fn wait<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    wait_0(thread, parameters).await
}

struct WaitGuard<'a, T: Thread + 'static> {
    thread: &'a T,
    carrier: Option<&'a Value>,
    metrics: &'a ristretto_types::ThreadMetrics,
    track_time: bool,
    started_at: Option<std::time::Instant>,
}

impl<T: Thread + 'static> Drop for WaitGuard<'_, T> {
    fn drop(&mut self) {
        if !self
            .thread
            .set_carrier_thread_status_fast(ThreadState::RUNNABLE.bits())
            && let Some(carrier) = self.carrier
        {
            let _ = set_thread_status(carrier, ThreadState::RUNNABLE);
        }
        self.metrics.clear_waiting_monitor();
        let elapsed_ns = self.started_at.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        self.metrics.record_waited(elapsed_ns, self.track_time);
    }
}

#[intrinsic_method("java/lang/Object.wait0(J)V", GreaterThan(JAVA_17))]
#[expect(
    clippy::too_many_lines,
    reason = "handles fast/fallback wait setup, virtual thread unmount, shutdown select, and interrupt clearing"
)]
pub async fn wait_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let millis = parameters.pop_long()?;
    let object = parameters.pop_reference()?;
    let Some(reference) = object else {
        return Err(InternalError("wait() called on null reference".to_string()));
    };

    if millis < 0 {
        return Err(IllegalArgumentException("timeout value is negative".to_string()).into());
    }

    // Use standard monitor wait / notify for all objects including Thread objects. Thread
    // termination calls notifyAll() on the Thread object's monitor, so Thread.join() works
    // correctly via the monitor mechanism.
    let monitor_id = get_monitor_id(&reference);
    if let Some(id) = monitor_id {
        let monitor = if let Some(reg) = thread.monitor_registry() {
            reg.monitor(id)
        } else {
            thread.vm()?.monitor_registry().monitor(id)
        };
        let track_time = if let Some(vm_metrics) = thread.vm_metrics() {
            vm_metrics
                .thread_contention_monitoring_enabled
                .load(std::sync::atomic::Ordering::Relaxed)
        } else {
            thread
                .vm()?
                .metrics()
                .thread_contention_monitoring_enabled
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        #[cfg(not(target_family = "wasm"))]
        let exit_state_fallback = if thread.vm_exit_state().is_some() {
            None
        } else {
            thread
                .vm()
                .ok()
                .and_then(|vm| ristretto_types::VmExitState::for_vm(&*vm).ok())
        };
        #[cfg(not(target_family = "wasm"))]
        let exit_state = thread.vm_exit_state().or(exit_state_fallback.as_deref());

        let logical_id = thread.logical_thread_id();
        let thread_id = thread.id();
        // On JDK 25+ (JEP 491), an unpinned virtual thread unmounts instead of pinning the carrier.
        if logical_id != thread_id {
            let _ = thread.try_unmount_for_wait(monitor.clone(), millis).await?;
        }
        let thread_ref = &*thread;
        let is_interrupted = || thread_ref.is_interrupted(false) || thread_ref.has_pending_stop();

        thread
            .metrics()
            .set_waiting_monitor(id, Value::Object(Some(reference)), false);
        let state = if millis == 0 {
            ThreadState::WAITING
        } else {
            ThreadState::TIMED_WAITING
        };
        let carrier_fallback = if thread.set_carrier_thread_status_fast(state.bits()) {
            None
        } else {
            let carrier = if logical_id == thread_id {
                thread.java_object().await
            } else {
                thread.carrier_object().await
            };
            let _ = set_thread_status(&carrier, state);
            Some(carrier)
        };
        let wait_guard = WaitGuard {
            thread: &*thread,
            carrier: carrier_fallback.as_ref(),
            metrics: thread.metrics(),
            track_time,
            started_at: if track_time {
                ristretto_types::metrics::monotonic_now()
            } else {
                None
            },
        };
        let interrupt_notify = thread.interrupt_notify();
        let wait_future = async {
            if millis == 0 {
                monitor
                    .wait_interruptibly_with_notify(logical_id, is_interrupted, interrupt_notify)
                    .await
            } else {
                let duration = Duration::from_millis(u64::try_from(millis)?);
                monitor
                    .wait_timeout_interruptibly(logical_id, duration, is_interrupted)
                    .await
            }
        };
        #[cfg(not(target_family = "wasm"))]
        let interrupted = if let Some(exit_state) = exit_state {
            tokio::select! {
                biased;
                () = exit_state.notified_shutdown_for(thread_id) => {
                    return Err(ristretto_types::Error::Exit(exit_state.exit_code().unwrap_or(0)));
                }
                result = wait_future => result?,
            }
        } else {
            wait_future.await?
        };
        #[cfg(target_family = "wasm")]
        let interrupted = wait_future.await?;
        drop(wait_guard);

        if thread.needs_thread_control_poll() {
            thread.poll_thread_control().await?;
        }

        if interrupted {
            // Clear the interrupt flag (consumed by InterruptedException)
            thread.is_interrupted(true);
            let current_object = thread.java_object().await;
            clear_thread_interrupted_flag(&current_object);
            return Err(InterruptedException("Thread interrupted while waiting".into()).into());
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{Object, Reference};

    #[tokio::test]
    async fn test_notify_all() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object_class = thread.class("java/lang/Object").await?;
        let object = Object::new(object_class)?;
        let object_value =
            Value::new_object(thread.vm()?.garbage_collector(), Reference::Object(object));

        // Acquire monitor
        if let Value::Object(Some(reference)) = &object_value {
            let monitor_id = get_monitor_id(reference).expect("monitor id");
            let vm = thread.vm()?;
            let monitor = vm.monitor_registry().monitor(monitor_id);
            monitor.acquire(thread.id()).await?;
        }

        let parameters = Parameters::new(vec![object_value]);
        let result = notify_all(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    // TODO: Add test for clone of Value::Object
    #[tokio::test]
    async fn test_clone() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Create a proper object for cloning test
        let object_class = thread.class("java/lang/Object").await?;
        let object = Object::new(object_class)?;
        let object_value =
            Value::new_object(thread.vm()?.garbage_collector(), Reference::Object(object));
        let parameters = Parameters::new(vec![object_value]);

        // This should fail because Object doesn't implement Cloneable
        let result = clone(thread, parameters).await;
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_clone_class_throws_clone_not_supported() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let string_class = thread.class("java/lang/String").await?;
        let class_object = string_class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = clone(thread, parameters).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                CloneNotSupportedException(_)
            ))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_object_fast_paths_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let prim_arr = Value::Object(Some(GcObject::try_from_primitive_slice(
            gc,
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32, 2],
        )?));

        // Malformed args -> Ok(None) on fast paths
        assert!(init_fast(&thread, &[])?.is_none());
        assert!(clone_fast(&thread, &[])?.is_none());
        assert!(get_class_fast(&thread, &[])?.is_none());
        assert!(hash_code_fast(&thread, &[])?.is_none());

        if let (Value::Object(Some(obj_gc)), Value::Object(Some(arr_gc))) = (&obj, &prim_arr) {
            let obj_bo = ristretto_classloader::BorrowedObject::from_gc_object(obj_gc);
            let arr_bo = ristretto_classloader::BorrowedObject::from_gc_object(arr_gc);
            assert!(init_fast(&thread, &[BorrowedValue::Object(Some(obj_bo))])?.is_some());
            assert!(clone_fast(&thread, &[BorrowedValue::Object(Some(arr_bo))])?.is_some());
            let _ = get_class_fast(&thread, &[BorrowedValue::Object(Some(arr_bo))])?;
            let _ = get_class_fast(&thread, &[BorrowedValue::Object(Some(obj_bo))])?;
            assert!(hash_code_fast(&thread, &[BorrowedValue::Object(Some(obj_bo))])?.is_some());
        }

        // Slow paths: init, clone (null error, array ok, Cloneable ArrayList ok), getClass, hashCode
        assert_eq!(
            init(thread.clone(), Parameters::new(vec![obj.clone()])).await?,
            None
        );
        assert!(
            clone(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );
        assert!(
            clone(thread.clone(), Parameters::new(vec![prim_arr.clone()]))
                .await?
                .is_some()
        );
        let list = thread
            .object("java/util/ArrayList", "", &[] as &[Value])
            .await?;
        assert!(
            clone(thread.clone(), Parameters::new(vec![list]))
                .await?
                .is_some()
        );

        assert!(
            get_class(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );
        assert!(
            get_class(thread.clone(), Parameters::new(vec![prim_arr]))
                .await?
                .is_some()
        );
        assert!(
            get_class(thread.clone(), Parameters::new(vec![obj.clone()]))
                .await?
                .is_some()
        );

        assert!(hash_code(thread.clone(), Parameters::new(vec![Value::Object(None)])).is_err());
        assert!(hash_code(thread.clone(), Parameters::new(vec![obj])).is_ok());

        // notify / notifyAll null errors
        assert!(notify(thread.clone(), Parameters::new(vec![Value::Object(None)])).is_err());
        assert!(notify_all(thread, Parameters::new(vec![Value::Object(None)])).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_notify_and_wait_paths() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;

        // wait null & negative timeout errors
        assert!(
            wait(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            wait(
                thread.clone(),
                Parameters::new(vec![obj.clone(), Value::Long(-1)]),
            )
            .await
            .is_err()
        );

        let Value::Object(Some(r)) = &obj else {
            return Err(InternalError("expected object".to_string()));
        };
        let monitor_id = get_monitor_id(r).expect("monitor id");
        let mon = vm.monitor_registry().monitor(monitor_id);
        mon.acquire(thread.logical_thread_id()).await?;

        // notify on owned monitor
        assert_eq!(
            notify(thread.clone(), Parameters::new(vec![obj.clone()]))?,
            None
        );

        // Timed wait with contention monitoring enabled
        vm.metrics()
            .thread_contention_monitoring_enabled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            wait(
                thread.clone(),
                Parameters::new(vec![obj.clone(), Value::Long(2)]),
            )
            .await?,
            None
        );

        // Interrupted wait(0) throws InterruptedException and clears flag
        thread.interrupt();
        let res = wait(thread.clone(), Parameters::new(vec![obj, Value::Long(0)])).await;
        assert!(matches!(
            res,
            Err(ristretto_types::Error::JavaError(InterruptedException(_)))
        ));
        mon.release(thread.logical_thread_id())?;
        Ok(())
    }
}
