use bitflags::bitflags;
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::VM;
use ristretto_types::handles::ThreadHandle;
use ristretto_types::{JavaError, Thread};
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use std::time::Duration;
#[cfg(any(
    target_family = "windows",
    target_os = "android",
    target_os = "freebsd",
    target_os = "ios",
    target_os = "linux",
    target_os = "macos",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "vxworks"
))]
use thread_priority::{ThreadPriority, ThreadPriorityValue, set_current_thread_priority};
use tracing::error;

bitflags! {
    /// Thread state flags matching thread state values used by Java.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct ThreadState: i32 {
        const TERMINATED = 0x02;
        const RUNNABLE = 0x04;
        const WAITING = 0x10;
        const TIMED_WAITING = 0x20;
        const BLOCKED = 0x400;
    }
}

/// Clear the Java-side `interrupted` field on a `java.lang.Thread` object (Java 14+).
///
/// Older JDKs track interrupt state purely in native code via `isInterrupted(Z)Z`, so a missing
/// field is ignored.
pub(crate) fn clear_thread_interrupted_flag(thread_object: &Value) {
    if let Ok(mut obj) = thread_object.as_object_mut() {
        let _ = obj.set_value("interrupted", Value::from(false));
    }
}

/// Set the thread status in the thread object, handling both old and new (Java 19+) layouts.
///
/// # Errors
/// if the thread object does not have a `threadStatus` field.
pub fn set_thread_status(thread_object: &Value, status: ThreadState) -> Result<()> {
    let mut thread_object = thread_object.as_object_mut()?;
    // Try to set via holder (Java 19+), fall back to direct field (older versions)
    if let Ok(holder_value) = thread_object.value("holder")
        && let Ok(mut holder) = holder_value.as_object_mut()
    {
        holder.set_value("threadStatus", Value::Int(status.bits()))?;
        return Ok(());
    }
    // For older Java versions, set directly on Thread object
    thread_object.set_value("threadStatus", Value::Int(status.bits()))?;
    Ok(())
}

/// Get the thread from the thread ID in the `eetop` field of the thread object.
/// Returns an error if the thread is not found (which can happen if the thread has terminated).
async fn get_thread<T: Thread + 'static>(
    thread: &Arc<T>,
    thread_object: &Value,
) -> Result<Arc<<<T as Thread>::Vm as VM>::ThreadType>> {
    let thread_id = {
        let thread_object = thread_object.as_object_ref()?;
        thread_object.value("eetop")?.as_i64()?
    };

    // eetop of 0 means the thread has terminated or not started
    if thread_id == 0 {
        return Err(JavaError::RuntimeException(
            "Thread has terminated or not started".to_string(),
        )
        .into());
    }

    let thread_id = u64::try_from(thread_id)?;
    let vm = thread.vm()?;
    let thread_handles = vm.thread_handles();
    let Some(thread_handle) = thread_handles.get(&thread_id).await else {
        return Err(
            JavaError::RuntimeException(format!("Thread not found for id {thread_id}")).into(),
        );
    };
    Ok(thread_handle.thread.clone())
}

#[intrinsic_method("java/lang/Thread.clearInterruptEvent()V", GreaterThanOrEqual(JAVA_17))]
pub fn clear_interrupt_event<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let _ = thread.is_interrupted(true);
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.countStackFrames()I", LessThanOrEqual(JAVA_11))]
pub async fn count_stack_frames<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = thread.frames().await?;
    let frames = i32::try_from(frames.len())?;
    Ok(Some(Value::Int(frames)))
}

#[intrinsic_method(
    "java/lang/Thread.currentCarrierThread()Ljava/lang/Thread;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn current_carrier_thread<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // TODO: correct this once threading is implemented
    current_thread(thread, parameters).await
}

#[intrinsic_method("java/lang/Thread.currentThread()Ljava/lang/Thread;", Any)]
pub async fn current_thread<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let thread = thread.java_object().await;
    Ok(Some(thread))
}

#[intrinsic_method(
    "java/lang/Thread.dumpThreads([Ljava/lang/Thread;)[[Ljava/lang/StackTraceElement;",
    Any
)]
pub fn dump_threads<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _threads = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.dumpThreads([Ljava/lang/Thread;)[[Ljava/lang/StackTraceElement;"
            .to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/Thread.ensureMaterializedForStackWalk(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ensure_materialized_for_stack_walk<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/Thread.findScopedValueBindings()Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn find_scoped_value_bindings<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.findScopedValueBindings()Ljava/lang/Object;".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/Thread.getNextThreadIdOffset()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn get_next_thread_id_offset<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let thread_id = vm.next_thread_id()?;
    let thread_id = i64::try_from(thread_id)?;
    Ok(Some(Value::from(thread_id)))
}

#[intrinsic_method(
    "java/lang/Thread.getStackTrace0()Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn get_stack_trace_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.getStackTrace0()Ljava/lang/Object;".to_string(),
    )
    .into())
}

#[intrinsic_method("java/lang/Thread.getThreads()[Ljava/lang/Thread;", Any)]
pub async fn get_threads<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let thread_handles = vm.thread_handles().read().await;
    let mut threads = Vec::new();

    for vm_thread_handle in thread_handles.values() {
        let vm_thread = &vm_thread_handle.thread;
        let thread_object = vm_thread.java_object().await;
        threads.push(thread_object);
    }

    let thread_class = thread.class("java/lang/Thread").await?;
    let reference = Reference::try_from((thread_class, threads))?;
    let threads = Value::new_object(vm.garbage_collector(), reference);
    Ok(Some(threads))
}

#[intrinsic_method("java/lang/Thread.holdsLock(Ljava/lang/Object;)Z", Any)]
pub fn holds_lock<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(JavaError::NullPointerException(None).into());
    };
    let monitor_id = crate::get_monitor_id(&reference.read());
    if let Some(id) = monitor_id {
        let vm = thread.vm()?;
        let monitor = vm.monitor_registry().monitor(id);
        return Ok(Some(Value::from(monitor.is_owned_by(thread.id()))));
    }
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("java/lang/Thread.interrupt0()V", Any)]
pub async fn interrupt_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_object = parameters.pop()?;
    if let Ok(instance_thread) = get_thread(&thread, &thread_object).await {
        instance_thread.interrupt();
    }
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.isAlive()Z", LessThanOrEqual(JAVA_11))]
pub async fn is_alive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_object = parameters.pop()?;
    let is_alive = get_thread(&thread, &thread_object).await.is_ok();
    Ok(Some(Value::from(is_alive)))
}

#[intrinsic_method("java/lang/Thread.isInterrupted(Z)Z", LessThanOrEqual(JAVA_11))]
pub async fn is_interrupted<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clear_interrupt = parameters.pop_bool()?;
    let thread_object = parameters.pop()?;

    if let Ok(instance_thread) = get_thread(&thread, &thread_object).await {
        let was_interrupted = instance_thread.is_interrupted(clear_interrupt);
        Ok(Some(Value::from(was_interrupted)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Thread.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.resume0()V", LessThanOrEqual(JAVA_17))]
pub fn resume_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsupportedOperationException(
        "java/lang/Thread.resume0()V is not supported".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/Thread.scopedValueCache()[Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn scoped_value_cache<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.scopedValueCache()[Ljava/lang/Object;".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/Thread.setCurrentThread(Ljava/lang/Thread;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn set_current_thread<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _thread = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.setCurrentThread(Ljava/lang/Thread;)V".to_string(),
    )
    .into())
}

#[intrinsic_method("java/lang/Thread.setNativeName(Ljava/lang/String;)V", Any)]
pub async fn set_native_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name = parameters.pop()?;
    if name.is_null() {
        return Err(
            JavaError::NullPointerException(Some("name cannot be null".to_string())).into(),
        );
    }
    let name = name.as_string()?;
    thread.set_name(&name).await;
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.setPriority0(I)V", Any)]
pub fn set_priority_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_priority = parameters.pop_int()?;

    #[cfg(not(any(
        target_family = "windows",
        target_os = "android",
        target_os = "freebsd",
        target_os = "ios",
        target_os = "linux",
        target_os = "macos",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "vxworks"
    )))]
    {
        let _ = new_priority;
    }

    #[cfg(any(
        target_family = "windows",
        target_os = "android",
        target_os = "freebsd",
        target_os = "ios",
        target_os = "linux",
        target_os = "macos",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "vxworks"
    ))]
    {
        let priority: ThreadPriority = match new_priority {
            ..=1 => ThreadPriority::Min,
            2..=9 => {
                let priority: u8;

                #[cfg(target_os = "macos")]
                {
                    priority = u8::try_from(new_priority)?
                        .saturating_mul(4)
                        .saturating_add(7);
                }

                #[cfg(target_os = "windows")]
                {
                    priority = match new_priority {
                        2 => 1,
                        3..=4 => 2,
                        5 => 3,
                        6 => 4,
                        7..=8 => 5,
                        _ => 6,
                    };
                }

                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    priority = u8::try_from(new_priority)?.saturating_mul(8);
                }

                let priority_value: ThreadPriorityValue = priority.try_into().map_err(|error| {
                    JavaError::RuntimeException(format!(
                        "Unable to determine thread priority: {error}"
                    ))
                })?;
                ThreadPriority::Crossplatform(priority_value)
            }
            _ => ThreadPriority::Max,
        };
        // Silently ignore permission errors when setting thread priority; on Linux,
        // this requires elevated privileges (CAP_SYS_NICE) which are typically not
        // available, matching the behavior of the standard JVM.
        let _ = set_current_thread_priority(priority);
    }

    Ok(None)
}

#[intrinsic_method(
    "java/lang/Thread.setScopedValueCache([Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn set_scoped_value_cache<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _cache = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.Thread.setScopedValueCache([Ljava/lang/Object;)V".to_string(),
    )
    .into())
}

#[intrinsic_method("java/lang/Thread.sleep(J)V", LessThanOrEqual(JAVA_17))]
pub async fn sleep<T: Thread + 'static>(
    #[cfg_attr(target_family = "wasm", expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let millis = parameters.pop_long()?;
    if millis < 0 {
        return Err(
            JavaError::IllegalArgumentException("timeout value is negative".to_string()).into(),
        );
    }
    let millis = u64::try_from(millis)?;
    let duration = Duration::from_millis(millis);

    #[cfg(target_family = "wasm")]
    std::thread::sleep(duration);

    #[cfg(not(target_family = "wasm"))]
    {
        let thread_object = thread.java_object().await;
        let _ = set_thread_status(&thread_object, ThreadState::TIMED_WAITING);
        let interrupted = thread.sleep(duration).await;
        let _ = set_thread_status(&thread_object, ThreadState::RUNNABLE);
        if interrupted {
            let _ = thread.is_interrupted(true);
            clear_thread_interrupted_flag(&thread_object);
            return Err(JavaError::InterruptedException("sleep interrupted".to_string()).into());
        }
    }

    Ok(None)
}

#[intrinsic_method("java/lang/Thread.sleep0(J)V", Equal(JAVA_21))]
pub async fn sleep_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // Java 21's Thread.sleep(long) converts milliseconds to nanoseconds before calling sleep0(long).
    sleep_nanos_0(thread, parameters).await
}

#[intrinsic_method("java/lang/Thread.sleepNanos0(J)V", GreaterThanOrEqual(JAVA_25))]
pub async fn sleep_nanos_0<T: Thread + 'static>(
    #[cfg_attr(target_family = "wasm", expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nanos = parameters.pop_long()?;
    if nanos < 0 {
        return Err(
            JavaError::IllegalArgumentException("timeout value is negative".to_string()).into(),
        );
    }
    let nanos = u64::try_from(nanos)?;
    let duration = Duration::from_nanos(nanos);

    #[cfg(target_family = "wasm")]
    std::thread::sleep(duration);

    #[cfg(not(target_family = "wasm"))]
    {
        let thread_object = thread.java_object().await;
        let _ = set_thread_status(&thread_object, ThreadState::TIMED_WAITING);
        let interrupted = thread.sleep(duration).await;
        let _ = set_thread_status(&thread_object, ThreadState::RUNNABLE);
        if interrupted {
            let _ = thread.is_interrupted(true);
            clear_thread_interrupted_flag(&thread_object);
            return Err(JavaError::InterruptedException("sleep interrupted".to_string()).into());
        }
    }

    Ok(None)
}

#[intrinsic_method("java/lang/Thread.start0()V", Any)]
#[expect(clippy::too_many_lines)]
pub async fn start_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_object = parameters.pop()?;

    // First, get the VM to generate a unique internal thread ID
    let vm = thread.vm()?;

    #[cfg_attr(target_family = "wasm", expect(unused_variables))]
    let (thread_class, internal_thread_id, is_daemon) = {
        let mut thread_object = thread_object.as_object_mut()?;
        let thread_class = thread_object.class().clone();

        // Check if thread has already been started (eetop != 0)
        let eetop = thread_object
            .value("eetop")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if eetop != 0 {
            return Ok(None);
        }

        // Check if this is a daemon thread
        // In Java 19+, daemon is in holder.daemon; in older versions, it's directly on Thread
        let is_daemon = if let Ok(holder_value) = thread_object.value("holder")
            && let Ok(holder) = holder_value.as_object_ref()
        {
            holder
                .value("daemon")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        } else {
            thread_object
                .value("daemon")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        };

        // Generate a unique internal thread ID for this execution
        let internal_thread_id = vm.next_thread_id()?;

        // Associate the Java Thread object with the new internal thread and set its ID in `eetop`
        thread_object.set_value("eetop", Value::from(internal_thread_id))?;
        (thread_class, internal_thread_id, is_daemon)
    };

    // Set thread status to RUNNABLE
    if let Err(error) = set_thread_status(&thread_object, ThreadState::RUNNABLE) {
        error!("Failed to set thread status to RUNNABLE: {error}");
    }

    let base_class = thread.class("java/lang/Thread").await?;
    let base_run = base_class.resolve_method("run", "()V")?;
    let run = thread_class.select_concrete_method(&base_run)?;
    let thread_value = thread_object.clone();

    // Create a new internal thread (Arc<Thread>) and register with the VM
    let new_thread = vm.create_thread(internal_thread_id)?;
    new_thread.set_java_object(thread_object.clone()).await;

    // Spawn a task to run the thread's run() method
    let spawn_thread = new_thread.clone();

    #[cfg(not(target_family = "wasm"))]
    {
        // Register the thread handle before spawning so concurrent Unsafe.unpark() or
        // Thread.interrupt() calls can always locate the thread once it starts executing.
        let thread_handles = vm.thread_handles();
        thread_handles
            .insert(
                internal_thread_id,
                ThreadHandle {
                    thread: new_thread,
                    daemon: is_daemon,
                    join_handle: None,
                },
            )
            .await?;

        // Execution can release its last VM reference before termination bookkeeping.
        // Keep the Java heap alive until the task finishes accessing its thread object.
        let spawn_vm = vm.clone();
        let join_handle = tokio::spawn(async move {
            let result = spawn_thread
                .execute(&run.declaring_class, &run.method, &[thread_value])
                .await;

            // Handle uncaught exceptions per JVM specification:
            // 1. Thread's uncaughtExceptionHandler
            // 2. ThreadGroup's uncaughtException
            // 3. Default uncaughtExceptionHandler
            if let Err(ristretto_types::Error::Throwable(throwable)) = result {
                let throwable_val = throwable.clone();
                let thread_ref = thread_object.clone();

                // Try to call the thread's dispatchUncaughtException method
                // which handles the full JVM dispatch chain
                let _ = spawn_thread
                    .invoke(
                        "java/lang/Thread",
                        "dispatchUncaughtException(Ljava/lang/Throwable;)V",
                        &[thread_ref, throwable_val],
                    )
                    .await;
            }

            // Cancelled tasks skip these Java heap updates; normal completion marks the
            // thread terminated while spawn_vm still owns its heap.
            if let Err(error) = set_thread_status(&thread_object, ThreadState::TERMINATED) {
                error!("Failed to set thread status to TERMINATED: {error}");
            }
            if let Ok(mut thread_obj) = thread_object.as_object_mut() {
                let result = thread_obj.set_value("eetop", Value::Long(0));
                if let Err(error) = result {
                    error!("Failed to set eetop to 0: {error}");
                }
            }

            // Per the JVM specification, Thread.exit() calls notifyAll() on the Thread object so
            // that Thread.join() callers are woken up via the monitor. We must acquire the monitor
            // before notifying to prevent a race where the join() caller checks isAlive() (true),
            // then the thread dies and notifies before wait() is called, causing a lost
            // notification.
            if let Value::Object(Some(ref reference)) = thread_object {
                let monitor_id = crate::get_monitor_id(&reference.read());
                if let Some(id) = monitor_id {
                    let monitor = spawn_vm.monitor_registry().monitor(id);
                    let thread_id = spawn_thread.id();
                    if monitor.acquire(thread_id).await.is_ok() {
                        let _ = monitor.notify_all(thread_id);
                        let _ = monitor.release(thread_id);
                    }
                }
            }

            // Note: We intentionally do NOT remove the thread handle here.
            // The VM's wait_for_non_daemon_threads() will await the JoinHandle
            // and clean up the handle. Removing it here would prevent proper
            // thread synchronization when calling Thread.join() or VM shutdown.
        });

        // Attach the join handle to the pre-registered entry; abort if the VM already halted.
        if let Some(mut handle) = thread_handles.get_mut(&internal_thread_id).await {
            handle.join_handle = Some(join_handle);
        } else {
            join_handle.abort();
        }

        // Yield to give the spawned task a chance to start running.
        // This helps ensure the new thread enters its run() method before
        // the calling thread continues, which is important for timing-sensitive
        // operations like checking thread state immediately after start().
        tokio::task::yield_now().await;
    }

    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let spawn_vm = vm.clone();
        let spawn_thread_id = internal_thread_id;
        wasm_bindgen_futures::spawn_local(async move {
            let _ = spawn_thread
                .execute(&run.declaring_class, &run.method, &[thread_value])
                .await;

            // Set thread status to TERMINATED and eetop to 0 after execution
            if let Err(error) = set_thread_status(&thread_object, ThreadState::TERMINATED) {
                error!("Failed to set thread status to TERMINATED: {error}");
            }
            if let Ok(mut thread_obj) = thread_object.as_object_mut()
                && let Err(error) = thread_obj.set_value("eetop", Value::Long(0))
            {
                error!("Failed to set eetop to 0: {error}");
            }

            // Remove the thread from the VM's thread handles
            // (WASM doesn't support JoinHandles, so we clean up here)
            let thread_handles = spawn_vm.thread_handles();
            thread_handles.remove(&spawn_thread_id).await;
        });

        // Register the thread handle without a JoinHandle for WASM
        let thread_handle = ThreadHandle::from(new_thread);
        let thread_handles = vm.thread_handles();
        thread_handles
            .insert(internal_thread_id, thread_handle)
            .await?;
    }

    #[cfg(all(target_family = "wasm", target_os = "wasi"))]
    {
        let spawn_vm = vm.clone();
        let spawn_thread_id = internal_thread_id;
        tokio::task::spawn_local(async move {
            let _ = spawn_thread
                .execute(&run.declaring_class, &run.method, &[thread_value])
                .await;

            if let Err(error) = set_thread_status(&thread_object, ThreadState::TERMINATED) {
                error!("Failed to set thread status to TERMINATED: {error}");
            }
            if let Ok(mut thread_obj) = thread_object.as_object_mut()
                && let Err(error) = thread_obj.set_value("eetop", Value::Long(0))
            {
                error!("Failed to set eetop to 0: {error}");
            }

            // Per the JVM specification, Thread.exit() calls notifyAll() on the
            // Thread object so Thread.join() callers are woken via the monitor.
            if let Value::Object(Some(ref reference)) = thread_object {
                let monitor_id = crate::get_monitor_id(&reference.read());
                if let Some(id) = monitor_id
                    && let Ok(monitor_vm) = spawn_thread.vm()
                {
                    let monitor = monitor_vm.monitor_registry().monitor(id);
                    let thread_id = spawn_thread.id();
                    if monitor.acquire(thread_id).await.is_ok() {
                        let _ = monitor.notify_all(thread_id);
                        let _ = monitor.release(thread_id);
                    }
                }
            }

            let thread_handles = spawn_vm.thread_handles();
            thread_handles.remove(&spawn_thread_id).await;
        });

        let thread_handle = ThreadHandle::from(new_thread);
        let thread_handles = vm.thread_handles();
        thread_handles
            .insert(internal_thread_id, thread_handle)
            .await?;

        tokio::task::yield_now().await;
    }

    Ok(None)
}

#[intrinsic_method(
    "java/lang/Thread.stop0(Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_17)
)]
pub fn stop_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsupportedOperationException(
        "java/lang/Thread.stop0(Ljava/lang/Object;)V is not supported".to_string(),
    )
    .into())
}

#[intrinsic_method("java/lang/Thread.suspend0()V", LessThanOrEqual(JAVA_17))]
pub fn suspend_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsupportedOperationException(
        "java/lang/Thread.suspend0()V is not supported".to_string(),
    )
    .into())
}

#[intrinsic_method("java/lang/Thread.yield()V", LessThanOrEqual(JAVA_17))]
pub async fn r#yield<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        tokio::task::yield_now().await;
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        std::thread::yield_now();
    }

    Ok(None)
}

#[intrinsic_method("java/lang/Thread.yield0()V", GreaterThanOrEqual(JAVA_21))]
pub async fn yield_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    r#yield(thread, parameters).await
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use ristretto_types::VM;

    /// Helper function to create a thread object for testing
    async fn create_thread<V: VM + 'static>(vm: &Arc<V>) -> Result<Value> {
        let thread_value = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        let thread_id = vm.next_thread_id()?;
        let thread = vm.create_thread(thread_id)?;
        let thread_handle = ThreadHandle::from(thread);
        let mut thread_handles = vm.thread_handles().write().await;
        thread_handles.insert(thread_id, thread_handle);
        {
            let mut thread_object = thread_value.as_object_mut()?;
            thread_object.set_value("eetop", Value::from(thread_id))?;
            thread_object.set_value("tid", Value::from(thread_id))?;
        }
        Ok(thread_value)
    }

    #[tokio::test]
    async fn test_clear_interrupt_event() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        thread.interrupt();
        assert!(thread.is_interrupted(false));

        let result = clear_interrupt_event(thread.clone(), Parameters::default())?;
        assert_eq!(result, None);
        assert!(!thread.is_interrupted(false));
        Ok(())
    }

    #[tokio::test]
    async fn test_count_stack_frames() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let result = count_stack_frames(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_current_carrier_thread() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = current_carrier_thread(thread, Parameters::default()).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_current_thread() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = current_thread(thread, Parameters::default()).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_dump_threads() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = dump_threads(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "java.lang.Thread.dumpThreads([Ljava/lang/Thread;)[[Ljava/lang/StackTraceElement;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_ensure_materialized_for_stack_walk() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let parameters = Parameters::default();
        let value = ensure_materialized_for_stack_walk(thread, parameters).expect("value");
        assert!(value.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_find_scoped_value_bindings() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = find_scoped_value_bindings(thread, Parameters::default());
        assert_eq!(
            "java.lang.Thread.findScopedValueBindings()Ljava/lang/Object;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_next_thread_id_offset() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_next_thread_id_offset(thread, Parameters::default())?;
        let thread_id = result.unwrap_or(Value::Long(0)).as_i64()?;
        assert!(thread_id > 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_trace_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_stack_trace_0(thread, Parameters::default());
        assert_eq!(
            "java.lang.Thread.getStackTrace0()Ljava/lang/Object;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_threads() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let value = get_threads(thread, Parameters::default())
            .await?
            .expect("threads");
        let threads: Vec<Value> = value.try_into()?;
        // At least one thread should exist (the main thread)
        assert_ne!(threads, [] as [Value; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn test_holds_lock() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = holds_lock(thread, Parameters::default());
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_interrupt_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let thread_instance = create_thread(&vm).await?;
        let mut parameters = Parameters::default();
        parameters.push(thread_instance);
        let result = interrupt_0(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_interrupted() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let thread_instance = create_thread(&vm).await?;
        let mut parameters = Parameters::default();
        parameters.push(thread_instance.clone());
        parameters.push(Value::from(false)); // clear interrupt
        let result = is_interrupted(thread.clone(), parameters)
            .await?
            .expect("was_cleared");
        let was_interrupted = result.as_bool()?;
        assert!(!was_interrupted);

        let mut parameters = Parameters::default();
        parameters.push(thread_instance.clone());
        let result = interrupt_0(thread.clone(), parameters).await?;
        assert_eq!(result, None);

        let mut parameters = Parameters::default();
        parameters.push(thread_instance);
        parameters.push(Value::from(true)); // clear interrupt
        let result = is_interrupted(thread, parameters)
            .await?
            .expect("was_cleared");
        let was_interrupted = result.as_bool()?;
        assert!(was_interrupted);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_resume_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = resume_0(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_scoped_value_cache() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = scoped_value_cache(thread, Parameters::default());
        assert_eq!(
            "java.lang.Thread.scopedValueCache()[Ljava/lang/Object;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_set_current_thread() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_current_thread(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "java.lang.Thread.setCurrentThread(Ljava/lang/Thread;)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_set_priority_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let thread_instance = create_thread(&vm).await?;
        let mut parameters = Parameters::default();
        parameters.push(thread_instance);
        parameters.push(Value::Int(7)); // newPriority
        let result = set_priority_0(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_scoped_value_cache() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_scoped_value_cache(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "java.lang.Thread.setScopedValueCache([Ljava/lang/Object;)V",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_sleep() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let millis = Value::Long(250);
        let start = std::time::Instant::now();
        let result = sleep(thread, Parameters::new(vec![millis])).await?;
        let elapsed = start.elapsed();
        assert_eq!(result, None);
        assert!(elapsed.as_millis() > 200);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_interrupted_sleep_clears_native_and_java_flags() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let thread_object = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        thread.set_java_object(thread_object.clone()).await;
        thread_object
            .as_object_mut()?
            .set_value("interrupted", Value::from(true))?;
        thread.interrupt();
        let result = sleep(thread.clone(), Parameters::new(vec![Value::Long(1)])).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                JavaError::InterruptedException(_)
            ))
        ));
        assert!(!thread.is_interrupted(false));
        assert!(
            !thread_object
                .as_object_ref()?
                .value("interrupted")?
                .as_bool()?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_sleep_0() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let nanos = Value::Long(250_000_000);
        let start = std::time::Instant::now();
        let result = sleep_0(thread, Parameters::new(vec![nanos])).await?;
        let elapsed = start.elapsed();
        assert_eq!(result, None);
        assert!(elapsed.as_millis() > 200);
        Ok(())
    }

    #[tokio::test]
    async fn test_sleep_nanos_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let millis = Value::Long(1000);
        let start = std::time::Instant::now();
        let result = sleep_nanos_0(thread, Parameters::new(vec![millis])).await?;
        let elapsed = start.elapsed();
        assert_eq!(result, None);
        assert!(elapsed.as_nanos() > 500);
        Ok(())
    }

    #[tokio::test]
    async fn test_stop_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = stop_0(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_suspend_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = suspend_0(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_yield() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = r#yield(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_yield_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = yield_0(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        Ok(())
    }
}
