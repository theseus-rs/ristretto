use bitflags::bitflags;
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::VM;
use ristretto_types::handles::ThreadHandle;
use ristretto_types::{Frame, JavaError, JavaObject, Thread};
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
    // Zero-allocation fast path: avoid `Arc<Field>` cloning and string-map lookup on hot
    // `Object.wait0` / `Unsafe.park` transitions.
    if let Value::Object(Some(gc_obj)) = thread_object {
        let borrowed = ristretto_classloader::BorrowedObject::from_gc_object(gc_obj);
        if let Some(Some(holder)) = borrowed.field_object_fast("holder")
            && holder
                .set_field_i32_fast("threadStatus", status.bits())
                .is_some()
        {
            return Ok(());
        }
        if borrowed
            .set_field_i32_fast("threadStatus", status.bits())
            .is_some()
        {
            return Ok(());
        }
    }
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

/// Returns `true` when `thread_object` represents a live (started and not yet terminated)
/// Java platform thread (`eetop != 0` and `threadStatus != TERMINATED`).
pub(crate) fn is_java_thread_alive(thread_object: &Value) -> bool {
    let Ok(obj) = thread_object.as_object_ref() else {
        return false;
    };
    let eetop = obj.value("eetop").and_then(|v| v.as_i64()).unwrap_or(0);
    if eetop == 0 {
        return false;
    }
    let status = if let Ok(holder) = obj.value("holder")
        && let Ok(holder_obj) = holder.as_object_ref()
    {
        holder_obj
            .value("threadStatus")
            .and_then(|v| v.as_i32())
            .unwrap_or(0)
    } else {
        obj.value("threadStatus")
            .and_then(|v| v.as_i32())
            .unwrap_or(0)
    };
    status != ThreadState::TERMINATED.bits()
}

/// Counts `(live_threads, daemon_threads)` registered with `vm`, excluding threads that have
/// already marked themselves terminated (`eetop == 0` or `threadStatus == TERMINATED`) while
/// their handle removal is still completing.
pub(crate) async fn live_thread_counts<V: VM + 'static>(vm: &V) -> (usize, usize) {
    let snapshot: Vec<(Arc<V::ThreadType>, bool)> = {
        let handles = vm.thread_handles().read().await;
        handles
            .values()
            .map(|h| (h.thread.clone(), h.daemon))
            .collect()
    };
    let mut live = 0usize;
    let mut daemon = 0usize;
    for (vm_thread, is_daemon) in snapshot {
        let java_thread = vm_thread.carrier_object().await;
        if is_java_thread_alive(&java_thread) {
            live = live.saturating_add(1);
            if is_daemon {
                daemon = daemon.saturating_add(1);
            }
        }
    }
    (live, daemon)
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

/// Zero-refcount fast path for `java/lang/Thread.currentCarrierThread()`.
///
/// # Errors
/// Never returns an error.
pub fn current_carrier_thread_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    _args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    Ok(thread.carrier_object_fast_return())
}

#[intrinsic_method(
    "java/lang/Thread.currentCarrierThread()Ljava/lang/Thread;",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = current_carrier_thread_fast
)]
pub async fn current_carrier_thread<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let carrier = thread.carrier_object().await;
    Ok(Some(carrier))
}

/// Zero-refcount fast path for `java/lang/Thread.currentThread()`.
///
/// # Errors
/// Never returns an error.
pub fn current_thread_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    _args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    Ok(thread.java_object_fast_return())
}

#[intrinsic_method(
    "java/lang/Thread.currentThread()Ljava/lang/Thread;",
    Any,
    fast_sync = current_thread_fast
)]
pub async fn current_thread<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let thread = thread.java_object().await;
    Ok(Some(thread))
}

/// Returns `true` for internal continuation/virtual-thread frames hidden from default stack
/// traces and `StackWalker` walks (matching `HotSpot`'s `@Hidden` frames on Loom internals).
#[must_use]
pub(crate) fn is_hidden_continuation_frame(
    class: &ristretto_classloader::Class,
    method: &ristretto_classloader::Method,
) -> bool {
    let cname = class.name();
    if cname == "jdk/internal/vm/Continuation"
        || cname.starts_with("java/lang/VirtualThread$VThreadContinuation")
        || (cname == "java/lang/Thread" && method.name() == "runWith")
    {
        return true;
    }
    cname == "java/lang/VirtualThread"
        && matches!(
            method.name(),
            "yieldContinuation"
                | "runContinuation"
                | "mount"
                | "unmount"
                | "afterYield"
                | "afterDone"
        )
}

/// Builds a `[Ljava/lang/StackTraceElement;` array for the given Java `Thread` object (platform
/// or virtual), or returns `Value::Object(None)` if the thread is null or not alive.
pub(crate) async fn build_thread_stack_trace<T: Thread + 'static>(
    thread: &Arc<T>,
    target_thread: &Value,
) -> Result<Value> {
    if target_thread.is_null() {
        return Ok(Value::Object(None));
    }

    let vm = thread.vm()?;
    let is_virtual = target_thread
        .as_object_ref()
        .is_ok_and(|obj| obj.class().name() == "java/lang/VirtualThread");

    let frames: Vec<Arc<T::Frame>> = if is_virtual {
        let (state, carrier_thread, cont) = {
            let obj = target_thread.as_object_ref()?;
            let state = obj.value("state").and_then(|v| v.as_i32()).unwrap_or(0);
            let carrier = obj.value("carrierThread").unwrap_or_else(|_| Value::null());
            let cont = obj.value("cont").unwrap_or_else(|_| Value::null());
            (state, carrier, cont)
        };
        // NEW (0) or TERMINATED (99) virtual threads have no stack trace.
        if state == 0 || state == 99 {
            return Ok(Value::Object(None));
        }
        if !carrier_thread.is_null() {
            let carrier_eetop = carrier_thread
                .as_object_ref()
                .ok()
                .and_then(|obj| obj.value("eetop").ok())
                .and_then(|v| v.as_i64().ok())
                .unwrap_or(0);
            let Ok(carrier_id) = u64::try_from(carrier_eetop) else {
                return Ok(Value::Object(None));
            };
            if carrier_id == thread.id() {
                thread.frames_for_current_continuation(None).await?
            } else {
                let target_vm_thread = {
                    let Some(handle) = vm.thread_handles().get(&carrier_id).await else {
                        return Ok(Value::Object(None));
                    };
                    handle.thread.clone()
                };
                return build_stack_trace_elements(
                    thread,
                    &vm,
                    &target_vm_thread
                        .frames_for_current_continuation(None)
                        .await?,
                )
                .await;
            }
        } else if !cont.is_null() {
            thread.continuation_frames(&cont).await?
        } else {
            return Ok(Value::Object(None));
        }
    } else {
        let eetop = target_thread
            .as_object_ref()?
            .value("eetop")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if eetop <= 0 {
            return Ok(Value::Object(None));
        }
        let Ok(target_id) = u64::try_from(eetop) else {
            return Ok(Value::Object(None));
        };
        let target_vm_thread = {
            let Some(handle) = vm.thread_handles().get(&target_id).await else {
                return Ok(Value::Object(None));
            };
            handle.thread.clone()
        };
        return build_stack_trace_elements(thread, &vm, &target_vm_thread.frames().await?).await;
    };

    build_stack_trace_elements(thread, &vm, &frames).await
}

async fn build_stack_trace_elements<T: Thread + 'static, F: Frame>(
    thread: &Arc<T>,
    vm: &Arc<T::Vm>,
    frames: &[Arc<F>],
) -> Result<Value> {
    let mut elements = Vec::with_capacity(frames.len());
    for frame in frames.iter().rev() {
        let class = frame.class();
        let method = frame.method();
        if is_hidden_continuation_frame(class, method) {
            continue;
        }
        let pc = frame.program_counter();
        let declaring_class = class.public_name().to_object(thread).await?;
        let method_name = method.name().to_object(thread).await?;
        let file_name = match class.source_file() {
            Some(source_file) => source_file.to_object(thread).await?,
            None => Value::Object(None),
        };
        let line_number = if method.is_native() {
            -2
        } else {
            let line = method.line_number(pc);
            if line == 0 {
                -1
            } else {
                i32::try_from(line).unwrap_or(-1)
            }
        };
        let ste = thread
            .object(
                "java/lang/StackTraceElement",
                "Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I",
                &[
                    declaring_class,
                    method_name,
                    file_name,
                    Value::Int(line_number),
                ],
            )
            .await?;
        if vm.java_major_version() >= JAVA_11.java() {
            let class_mirror = class.to_object(thread).await?;
            let class_loader_name =
                match crate::java::lang::stacktraceelement::class_loader_name(&class_mirror)? {
                    Some(name) => thread.intern_string(&name).await?,
                    None => Value::Object(None),
                };
            let module_name_str = class.module_name()?;
            let module_version_str = match module_name_str.as_deref() {
                Some(name) => crate::java::lang::stacktraceelement::module_version(thread, name)?,
                None => None,
            };
            let module_name = match module_name_str {
                Some(name) => thread.intern_string(&name).await?,
                None => Value::Object(None),
            };
            let module_version = match module_version_str {
                Some(version) => thread.intern_string(&version).await?,
                None => Value::Object(None),
            };
            let mut ste_obj = ste.as_object_mut()?;
            ste_obj.set_value("declaringClassObject", class_mirror)?;
            ste_obj.set_value("classLoaderName", class_loader_name)?;
            ste_obj.set_value("moduleName", module_name)?;
            ste_obj.set_value("moduleVersion", module_version)?;
        }
        elements.push(ste);
    }

    let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
    let reference = Reference::try_from((ste_array_class, elements))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

#[intrinsic_method(
    "java/lang/Thread.dumpThreads([Ljava/lang/Thread;)[[Ljava/lang/StackTraceElement;",
    Any
)]
pub async fn dump_threads<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let threads_array = parameters.pop()?;
    if threads_array.is_null() {
        return Err(JavaError::NullPointerException(None).into());
    }
    let thread_objects: Vec<Value> = {
        let (_class, elements) = threads_array.as_class_vec_ref()?;
        elements.clone()
    };

    let mut traces = Vec::with_capacity(thread_objects.len());
    for target in &thread_objects {
        traces.push(build_thread_stack_trace(&thread, target).await?);
    }

    let vm = thread.vm()?;
    let array_class = thread.class("[[Ljava/lang/StackTraceElement;").await?;
    let reference = Reference::try_from((array_class, traces))?;
    let result = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(result))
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
pub async fn find_scoped_value_bindings<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let bindings = thread.find_scoped_value_bindings().await?;
    Ok(Some(bindings))
}

#[derive(Debug)]
struct NextThreadIdAddress(i64);

#[intrinsic_method(
    "java/lang/Thread.getNextThreadIdOffset()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn get_next_thread_id_offset<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let cell = vm.resource_manager().get_or_init(|| {
        let addr = vm.native_memory().allocate(size_of::<i64>()).unwrap_or(0);
        if addr != 0 {
            // Start Java thread identifiers at 3 (after primordial thread 1 and initial VM threads).
            let initial = vm
                .next_thread_id()
                .ok()
                .and_then(|id| i64::try_from(id).ok())
                .unwrap_or(3)
                .max(3);
            vm.native_memory().write_bytes(addr, &initial.to_ne_bytes());
        }
        NextThreadIdAddress(addr)
    })?;
    if cell.0 == 0 {
        return Err(ristretto_types::Error::InternalError(
            "failed to allocate ThreadIdentifiers counter".to_string(),
        ));
    }
    Ok(Some(Value::Long(cell.0)))
}

#[intrinsic_method(
    "java/lang/Thread.getStackTrace0()Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_stack_trace_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(target_thread) = parameters.pop() else {
        return Ok(Some(Value::Object(None)));
    };
    let trace = build_thread_stack_trace(&thread, &target_thread).await?;
    Ok(Some(trace))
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
        let thread_object = vm_thread.carrier_object().await;
        if is_java_thread_alive(&thread_object) {
            threads.push(thread_object);
        }
    }

    let thread_class = thread.class("[Ljava/lang/Thread;").await?;
    let reference = Reference::try_from((thread_class, threads))?;
    let threads = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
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
    let monitor_id = crate::get_monitor_id(&reference);
    if let Some(id) = monitor_id {
        let vm = thread.vm()?;
        let monitor = vm.monitor_registry().monitor(id);
        return Ok(Some(Value::from(
            monitor.is_owned_by(thread.logical_thread_id()),
        )));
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
pub async fn resume_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_object = parameters.pop()?;
    if let Ok(target) = get_thread(&thread, &thread_object).await {
        target.resume_thread();
    }
    Ok(None)
}

/// Zero-refcount fast path for `java/lang/Thread.scopedValueCache()`.
///
/// # Errors
/// Never returns an error.
pub fn scoped_value_cache_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    _args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    Ok(thread.scoped_value_cache_fast_return())
}

#[intrinsic_method(
    "java/lang/Thread.scopedValueCache()[Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = scoped_value_cache_fast
)]
pub async fn scoped_value_cache<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let cache = thread.scoped_value_cache().await;
    Ok(Some(cache))
}

#[intrinsic_method(
    "java/lang/Thread.setCurrentThread(Ljava/lang/Thread;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_current_thread<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let target = parameters.pop()?;
    let _carrier = parameters.pop()?;
    thread.set_current_thread(target).await;
    Ok(None)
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
pub async fn set_scoped_value_cache<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cache = parameters.pop()?;
    thread.set_scoped_value_cache(cache).await;
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.sleep(J)V", LessThanOrEqual(JAVA_17))]
pub async fn sleep<T: Thread + 'static>(
    thread: Arc<T>,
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

    let carrier_object = thread.carrier_object().await;
    let track_time = thread.vm().is_ok_and(|vm| {
        vm.metrics()
            .thread_contention_monitoring_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    });
    let started_at = if track_time {
        ristretto_types::metrics::monotonic_now()
    } else {
        None
    };
    let _ = set_thread_status(&carrier_object, ThreadState::TIMED_WAITING);
    let interrupted = thread.sleep(duration).await;
    let _ = set_thread_status(&carrier_object, ThreadState::RUNNABLE);
    let elapsed_ns = started_at.map_or(0, |s| {
        u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
    });
    thread.metrics().record_waited(elapsed_ns, track_time);
    thread.poll_thread_control().await?;
    if interrupted {
        let _ = thread.is_interrupted(true);
        clear_thread_interrupted_flag(&carrier_object);
        return Err(JavaError::InterruptedException("sleep interrupted".to_string()).into());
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
    thread: Arc<T>,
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

    let carrier_object = thread.carrier_object().await;
    let track_time = thread.vm().is_ok_and(|vm| {
        vm.metrics()
            .thread_contention_monitoring_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    });
    let started_at = if track_time {
        ristretto_types::metrics::monotonic_now()
    } else {
        None
    };
    let _ = set_thread_status(&carrier_object, ThreadState::TIMED_WAITING);
    let interrupted = thread.sleep(duration).await;
    let _ = set_thread_status(&carrier_object, ThreadState::RUNNABLE);
    let elapsed_ns = started_at.map_or(0, |s| {
        u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
    });
    thread.metrics().record_waited(elapsed_ns, track_time);
    thread.poll_thread_control().await?;
    if interrupted {
        let _ = thread.is_interrupted(true);
        clear_thread_interrupted_flag(&carrier_object);
        return Err(JavaError::InterruptedException("sleep interrupted".to_string()).into());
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
        struct CompletionGuard(tokio::sync::watch::Sender<bool>);
        impl Drop for CompletionGuard {
            fn drop(&mut self) {
                let _ = self.0.send(true);
            }
        }

        let (done_tx, done_rx) = tokio::sync::watch::channel(false);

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
                    abort_handle: None,
                    completed: Some(done_rx),
                },
            )
            .await?;
        let live_threads = thread_handles.read().await.len();
        vm.metrics().record_thread_started(live_threads);

        // Execution can release its last VM reference before termination bookkeeping.
        // Keep the Java heap alive until the task finishes accessing its thread object.
        let spawn_vm = Arc::downgrade(&vm);
        let keep_vm = (!is_daemon).then(|| vm.clone());
        let task = async move {
            let _completion_guard = CompletionGuard(done_tx);
            let _keep_vm = keep_vm;
            if let Some(spawn_vm_ref) = spawn_vm.upgrade()
                && let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(&*spawn_vm_ref)
                && hooks.is_active()
            {
                hooks.notify_thread_start(internal_thread_id, thread_object.clone());
            }
            let result = spawn_thread
                .execute(&run.declaring_class, &run.method, &[thread_value])
                .await;

            // Handle uncaught exceptions per JVM specification:
            // 1. Thread's uncaughtExceptionHandler
            // 2. ThreadGroup's uncaughtException
            // 3. Default uncaughtExceptionHandler
            match result {
                Ok(_) => {}
                Err(ristretto_types::Error::Exit(_)) => {
                    // VM halted via System.exit / Runtime.halt; do not mark the thread
                    // TERMINATED or notify join() waiters so halted threads cannot resume.
                    if let Some(spawn_vm) = spawn_vm.upgrade() {
                        let _ = spawn_vm.thread_handles().remove(&internal_thread_id).await;
                    }
                    return;
                }
                Err(ristretto_types::Error::Throwable(throwable)) => {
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
                Err(error) => {
                    error!(
                        "Unhandled VM error on thread {}: {error}",
                        spawn_thread.id()
                    );
                }
            }

            // If another thread halted the VM concurrently, exit immediately without marking
            // this thread TERMINATED or waking Thread.join() callers.
            if let Some(spawn_vm_ref) = spawn_vm.upgrade()
                && ristretto_types::VmExitState::for_vm(&*spawn_vm_ref)
                    .is_ok_and(|state| state.exit_code().is_some())
            {
                let _ = spawn_vm_ref
                    .thread_handles()
                    .remove(&internal_thread_id)
                    .await;
                return;
            }

            // Notify JVMTI listeners of thread termination before marking the thread dead.
            if let Some(spawn_vm_ref) = spawn_vm.upgrade()
                && let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(&*spawn_vm_ref)
                && hooks.is_active()
            {
                hooks.notify_thread_end(internal_thread_id, thread_object.clone());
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
            if let Value::Object(Some(reference)) = &thread_object {
                let monitor_id = crate::get_monitor_id(reference);
                if let Some(id) = monitor_id
                    && let Some(spawn_vm) = spawn_vm.upgrade()
                {
                    reference.inflate_monitor_async().await;
                    let monitor = spawn_vm.monitor_registry().monitor(id);
                    let thread_id = spawn_thread.id();
                    if monitor.acquire(thread_id).await.is_ok() {
                        let _ = monitor.notify_all(thread_id);
                        let _ = monitor.release(thread_id);
                    }
                }
            }

            // Remove the terminated thread from the live thread registry so finished
            // threads do not accumulate in long-running VMs and Thread.getThreads() only
            // observes live threads.
            if let Some(spawn_vm) = spawn_vm.upgrade() {
                let _ = spawn_vm.thread_handles().remove(&internal_thread_id).await;
                spawn_vm.release_thread_resources(internal_thread_id);
            }
        };
        // Spawn onto the VM's persistent multi-threaded Tokio runtime handle when available so
        // Java threads (including lazily started ReferenceHandler/Finalizer daemons) launched from
        // a JNI/FFM upcall's temporary current-thread runtime are not aborted when the upcall
        // returns. Never spawn onto a `CurrentThread` VM handle from an upcall helper thread
        // because the VM's sole driver thread is blocked waiting for the upcall to return.
        let join_handle = if let Some(handle) =
            vm.resource_manager().get::<tokio::runtime::Handle>()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            handle.spawn(task)
        } else {
            tokio::spawn(task)
        };

        // Attach the join handle to the pre-registered entry; abort if the VM already halted
        // or if the task already completed and unregistered itself.
        if let Some(mut handle) = thread_handles.get_mut(&internal_thread_id).await {
            handle.abort_handle = Some(join_handle.abort_handle());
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

    #[cfg(target_family = "wasm")]
    {
        use futures_util::future::{AbortHandle, Abortable};
        let spawn_vm = Arc::downgrade(&vm);
        let keep_vm = (!is_daemon).then(|| vm.clone());
        let (abort_handle, registration) = AbortHandle::new_pair();
        let task = Abortable::new(
            async move {
                let _keep_vm = keep_vm;
                if let Some(spawn_vm_ref) = spawn_vm.upgrade()
                    && let Some(hooks) =
                        ristretto_types::JvmtiHookRegistry::try_for_vm(&*spawn_vm_ref)
                    && hooks.is_active()
                {
                    hooks.notify_thread_start(internal_thread_id, thread_object.clone());
                }
                match spawn_thread
                    .execute(&run.declaring_class, &run.method, &[thread_value])
                    .await
                {
                    Ok(_) => {}
                    Err(ristretto_types::Error::Exit(_)) => {
                        if let Some(spawn_vm) = spawn_vm.upgrade() {
                            let _ = spawn_vm.thread_handles().remove(&internal_thread_id).await;
                        }
                        return;
                    }
                    Err(ristretto_types::Error::Throwable(throwable)) => {
                        let throwable_val = throwable.clone();
                        let thread_ref = thread_object.clone();
                        let _ = spawn_thread
                            .invoke(
                                "java/lang/Thread",
                                "dispatchUncaughtException(Ljava/lang/Throwable;)V",
                                &[thread_ref, throwable_val],
                            )
                            .await;
                    }
                    Err(error) => {
                        error!(
                            "Unhandled VM error on thread {}: {error}",
                            spawn_thread.id()
                        );
                        if let Some(spawn_vm_ref) = spawn_vm.upgrade() {
                            let stderr = spawn_vm_ref.stderr();
                            let mut guard = stderr.lock().await;
                            let _ = writeln!(
                                guard,
                                "Unhandled VM error on thread {}: {error}",
                                spawn_thread.id()
                            );
                        }
                    }
                }
                if let Some(spawn_vm_ref) = spawn_vm.upgrade()
                    && let Some(hooks) =
                        ristretto_types::JvmtiHookRegistry::try_for_vm(&*spawn_vm_ref)
                    && hooks.is_active()
                {
                    hooks.notify_thread_end(internal_thread_id, thread_object.clone());
                }
                if let Err(error) = set_thread_status(&thread_object, ThreadState::TERMINATED) {
                    error!("Failed to set thread status to TERMINATED: {error}");
                }
                if let Ok(mut thread_obj) = thread_object.as_object_mut()
                    && let Err(error) = thread_obj.set_value("eetop", Value::Long(0))
                {
                    error!("Failed to set eetop to 0: {error}");
                }
                if let Some(spawn_vm) = spawn_vm.upgrade() {
                    if let Value::Object(Some(reference)) = &thread_object {
                        let monitor_id = crate::get_monitor_id(reference);
                        if let Some(id) = monitor_id {
                            reference.inflate_monitor_async().await;
                            let monitor = spawn_vm.monitor_registry().monitor(id);
                            let thread_id = spawn_thread.id();
                            if monitor.acquire(thread_id).await.is_ok() {
                                let _ = monitor.notify_all(thread_id);
                                let _ = monitor.release(thread_id);
                            }
                        }
                    }
                    spawn_vm.thread_handles().remove(&internal_thread_id).await;
                }
            },
            registration,
        );
        let mut thread_handle = ThreadHandle::from(new_thread);
        thread_handle.daemon = is_daemon;
        thread_handle.abort_handle = Some(abort_handle);
        vm.thread_handles()
            .insert(internal_thread_id, thread_handle)
            .await?;
        #[cfg(target_os = "unknown")]
        wasm_bindgen_futures::spawn_local(async move {
            let _ = task.await;
        });
        #[cfg(target_os = "wasi")]
        {
            let fut = async move {
                let _ = task.await;
            };
            if let Some(spawner) = vm
                .resource_manager()
                .get::<ristretto_types::WasiLocalSpawner>()
            {
                spawner.spawn(fut);
            } else {
                tokio::task::spawn_local(fut);
            }
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "java/lang/Thread.stop0(Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn stop_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throwable_val = parameters.pop()?;
    let thread_object = parameters.pop()?;

    let throwable = if throwable_val.is_null() {
        thread
            .object("java/lang/ThreadDeath", "", &[] as &[Value])
            .await?
    } else {
        throwable_val
    };

    let target_id = thread_object
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("eetop").ok())
        .and_then(|val| val.as_i64().ok())
        .and_then(|id| u64::try_from(id).ok());

    if target_id == Some(thread.id()) {
        return Err(ristretto_types::Error::Throwable(throwable));
    }
    let current = thread.java_object().await;
    if let (Value::Object(Some(cur)), Value::Object(Some(tgt))) = (&current, &thread_object)
        && cur.ptr_eq(tgt)
    {
        return Err(ristretto_types::Error::Throwable(throwable));
    }

    if let Ok(target) = get_thread(&thread, &thread_object).await {
        target.request_stop(throwable);
    }
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.suspend0()V", LessThanOrEqual(JAVA_17))]
pub async fn suspend_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let thread_object = parameters.pop()?;
    if let Ok(target) = get_thread(&thread, &thread_object).await {
        target.suspend_thread();
        if target.id() == thread.id() {
            thread.poll_thread_control().await?;
        }
    }
    Ok(None)
}

#[intrinsic_method("java/lang/Thread.yield()V", LessThanOrEqual(JAVA_17))]
pub async fn r#yield<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    thread.poll_thread_control().await?;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        tokio::task::yield_now().await;
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        std::thread::yield_now();
    }

    thread.poll_thread_control().await?;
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
    async fn test_dump_threads() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let thread_obj = thread.java_object().await;
        let thread_array_class = thread.class("[Ljava/lang/Thread;").await?;
        let threads_arg = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((thread_array_class, vec![thread_obj]))?,
        )
        .await?;
        let result = dump_threads(thread, Parameters::new(vec![threads_arg])).await?;
        assert!(result.is_some());
        Ok(())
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
    async fn test_find_scoped_value_bindings() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = find_scoped_value_bindings(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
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
    async fn test_get_stack_trace_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let thread_obj = thread.java_object().await;
        let result = get_stack_trace_0(thread, Parameters::new(vec![thread_obj])).await?;
        assert!(result.is_some());
        Ok(())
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
    async fn test_resume_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let thread_class = thread.class("java.lang.Thread").await?;
        let mut obj = ristretto_classloader::Object::new(thread_class)?;
        obj.set_value("eetop", Value::Long(i64::try_from(thread.id())?))?;
        let thread_obj = Value::new_object(vm.garbage_collector(), Reference::Object(obj));
        thread.set_java_object(thread_obj.clone()).await;
        vm.thread_handles()
            .insert(thread.id(), ThreadHandle::from(thread.clone()))
            .await?;

        thread.suspend_thread();
        let result = resume_0(thread.clone(), Parameters::new(vec![thread_obj])).await?;
        assert_eq!(result, None);
        thread.poll_thread_control().await?;
        let _ = vm.thread_handles().remove(&thread.id()).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_scoped_value_cache() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = scoped_value_cache(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_current_thread() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let carrier = thread.carrier_object().await;
        let virtual_thread = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        virtual_thread
            .as_object_mut()?
            .set_value("tid", Value::Long(42))?;

        let result = set_current_thread(
            thread.clone(),
            Parameters::new(vec![carrier.clone(), virtual_thread.clone()]),
        )
        .await?;
        assert_eq!(result, None);
        assert_eq!(
            current_thread(thread.clone(), Parameters::default()).await?,
            Some(virtual_thread)
        );
        assert_eq!(
            current_carrier_thread(thread.clone(), Parameters::default()).await?,
            Some(carrier.clone())
        );
        assert_ne!(thread.logical_thread_id(), thread.id());

        let result = set_current_thread(
            thread.clone(),
            Parameters::new(vec![carrier.clone(), carrier.clone()]),
        )
        .await?;
        assert_eq!(result, None);
        assert_eq!(
            current_thread(thread.clone(), Parameters::default()).await?,
            Some(carrier)
        );
        assert_eq!(thread.logical_thread_id(), thread.id());
        Ok(())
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
    async fn test_set_scoped_value_cache() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let array_class = thread.class("[Ljava/lang/Object;").await?;
        let cache = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((array_class, vec![Value::Object(None); 4]))?,
        )
        .await?;
        let result =
            set_scoped_value_cache(thread.clone(), Parameters::new(vec![cache.clone()])).await?;
        assert_eq!(result, None);
        let fetched = scoped_value_cache(thread, Parameters::default()).await?;
        assert_eq!(fetched, Some(cache));
        Ok(())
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
    async fn test_stop_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let thread_class = thread.class("java.lang.Thread").await?;
        let mut obj = ristretto_classloader::Object::new(thread_class)?;
        obj.set_value("eetop", Value::Long(i64::try_from(thread.id())?))?;
        let thread_obj = Value::new_object(vm.garbage_collector(), Reference::Object(obj));
        thread.set_java_object(thread_obj.clone()).await;

        let result = stop_0(
            thread.clone(),
            Parameters::new(vec![thread_obj, Value::Object(None)]),
        )
        .await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));

        // Stopping a null/unstarted thread is a safe no-op
        let noop = stop_0(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await?;
        assert_eq!(noop, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_suspend_0() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        // Suspending an unstarted/null thread is a safe no-op
        let result = suspend_0(thread, Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(result, None);
        Ok(())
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

    #[tokio::test]
    async fn test_thread_helpers_and_fast_paths() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        // Non-object / null checks
        assert!(!is_java_thread_alive(&Value::Int(0)));
        assert!(!is_java_thread_alive(&Value::Object(None)));
        clear_thread_interrupted_flag(&Value::Int(0));
        let (live, _daemon) = live_thread_counts(vm.as_ref()).await;
        assert!(live >= 1);

        // get_thread error paths (eetop == 0 and unknown id)
        let fresh = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        assert!(!is_java_thread_alive(&fresh));
        assert!(get_thread(&thread, &fresh).await.is_err());
        fresh
            .as_object_mut()?
            .set_value("eetop", Value::Long(999_999))?;
        assert!(get_thread(&thread, &fresh).await.is_err());

        // is_hidden_continuation_frame
        let cont_cls = thread.class("jdk/internal/vm/Continuation").await?;
        let any_m = cont_cls.methods().into_iter().next().expect("method");
        assert!(is_hidden_continuation_frame(&cont_cls, &any_m));
        let vt_cls = thread.class("java/lang/VirtualThread").await?;
        if let Some(m) = vt_cls.methods().into_iter().find(|m| m.name() == "mount") {
            assert!(is_hidden_continuation_frame(&vt_cls, &m));
        }
        let str_cls = thread.class("java/lang/String").await?;
        let str_m = str_cls.method("length", "()I").expect("length");
        assert!(!is_hidden_continuation_frame(&str_cls, &str_m));

        // Fast paths + set_native_name null + holds_lock owned/null + set_priority_0 ranges
        let _ = current_carrier_thread_fast(&thread, &[])?;
        let _ = current_thread_fast(&thread, &[])?;
        let _ = scoped_value_cache_fast(&thread, &[])?;
        assert!(
            set_native_name(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );
        assert!(holds_lock(thread.clone(), Parameters::new(vec![Value::Object(None)])).is_err());
        let lock_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let Value::Object(Some(r)) = &lock_obj else {
            return Err(ristretto_types::Error::InternalError(
                "expected obj".to_string(),
            ));
        };
        let monitor_id = crate::get_monitor_id(r).expect("monitor id");
        let mon = vm.monitor_registry().monitor(monitor_id);
        mon.acquire(thread.logical_thread_id()).await?;
        assert_eq!(
            holds_lock(thread.clone(), Parameters::new(vec![lock_obj.clone()]))?,
            Some(Value::from(true))
        );
        mon.release(thread.logical_thread_id())?;
        for prio in [1, 5, 10] {
            set_priority_0(thread.clone(), Parameters::new(vec![Value::Int(prio)]))?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_build_thread_stack_trace_platform_and_virtual() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;

        // Null target & get_stack_trace_0 empty params & dump_threads null
        assert_eq!(
            build_thread_stack_trace(&thread, &Value::Object(None)).await?,
            Value::Object(None)
        );
        assert_eq!(
            get_stack_trace_0(thread.clone(), Parameters::default()).await?,
            Some(Value::Object(None))
        );
        assert!(
            dump_threads(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );

        // Platform thread: eetop=0, unknown eetop, and live thread
        let unstarted = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        assert_eq!(
            build_thread_stack_trace(&thread, &unstarted).await?,
            Value::Object(None)
        );
        unstarted
            .as_object_mut()?
            .set_value("eetop", Value::Long(888_888))?;
        assert_eq!(
            build_thread_stack_trace(&thread, &unstarted).await?,
            Value::Object(None)
        );

        // VirtualThread branches: NEW (0), TERMINATED (99), carrier==self, carrier==other,
        // carrier==unknown, unmounted with cont, unmounted without cont
        let vt_cls = thread.class("java/lang/VirtualThread").await?;
        let vt = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(vt_cls)?,
        );
        for state in [0, 99] {
            vt.as_object_mut()?.set_value("state", Value::Int(state))?;
            assert_eq!(
                build_thread_stack_trace(&thread, &vt).await?,
                Value::Object(None)
            );
        }
        vt.as_object_mut()?.set_value("state", Value::Int(2))?;
        // Unmounted with null cont -> null
        assert_eq!(
            build_thread_stack_trace(&thread, &vt).await?,
            Value::Object(None)
        );
        // Unmounted with non-null cont -> empty array
        let dummy_cont = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        vt.as_object_mut()?.set_value("cont", dummy_cont)?;
        assert!(!build_thread_stack_trace(&thread, &vt).await?.is_null());
        // Mounted on current carrier
        let carrier = thread.carrier_object().await;
        vt.as_object_mut()?.set_value("carrierThread", carrier)?;
        assert!(!build_thread_stack_trace(&thread, &vt).await?.is_null());
        // Mounted on another registered carrier
        let other_carrier = create_thread(&vm).await?;
        vt.as_object_mut()?
            .set_value("carrierThread", other_carrier)?;
        assert!(!build_thread_stack_trace(&thread, &vt).await?.is_null());
        // Mounted on unknown carrier id
        vt.as_object_mut()?.set_value("carrierThread", unstarted)?;
        assert_eq!(
            build_thread_stack_trace(&thread, &vt).await?,
            Value::Object(None)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_live_stack_trace_and_dump_threads_with_frames() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction, LineNumber};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
        };

        let (vm, thread) = crate::test::java25_thread().await?;
        let boot = vm.class_loader().read().await.clone();
        let mut cp = ConstantPool::default();
        let this_c = cp.add_class("com/test/TraceFrame")?;
        let sup_c = cp.add_class("java/lang/Object")?;
        let t_cls = cp.add_class("java/lang/Thread")?;
        let m_cur = cp.add_method_ref(t_cls, "currentThread", "()Ljava/lang/Thread;")?;
        let m_st = cp.add_method_ref(t_cls, "getStackTrace", "()[Ljava/lang/StackTraceElement;")?;
        let code_name = cp.add_utf8("Code")?;
        let lnt_name = cp.add_utf8("LineNumberTable")?;
        let sf_name = cp.add_utf8("SourceFile")?;
        let sf_val = cp.add_utf8("TraceFrame.java")?;
        let fn_name = cp.add_utf8("capture")?;
        let fn_desc = cp.add_utf8("()[Ljava/lang/StackTraceElement;")?;
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_c,
            super_class: sup_c,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: fn_name,
                descriptor_index: fn_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 2,
                    code: vec![
                        Instruction::Invokestatic(m_cur),
                        Instruction::Invokevirtual(m_st),
                        Instruction::Areturn,
                    ],
                    exception_table: Vec::new(),
                    attributes: vec![Attribute::LineNumberTable {
                        name_index: lnt_name,
                        line_numbers: vec![LineNumber {
                            start_pc: 0,
                            line_number: 42,
                        }],
                    }],
                }],
            }],
            attributes: vec![Attribute::SourceFile {
                name_index: sf_name,
                source_file_index: sf_val,
            }],
            ..Default::default()
        };
        let cls = ristretto_classloader::Class::from(Some(Arc::downgrade(&boot)), cf)?;
        boot.register(cls.clone()).await?;
        let method = cls
            .method("capture", "()[Ljava/lang/StackTraceElement;")
            .expect("capture");
        let trace = thread
            .execute(&cls, &method, &[] as &[Value])
            .await?
            .expect("trace");
        assert_ne!(trace.as_class_vec_ref()?.1, [] as [Value; 0]);

        let t_arr_cls = thread.class("[Ljava/lang/Thread;").await?;
        let cur_t = thread.carrier_object().await;
        let t_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((t_arr_cls, vec![cur_t, Value::Object(None)]))?,
        )
        .await?;
        let dumped = dump_threads(thread, Parameters::new(vec![t_arr]))
            .await?
            .expect("dumped");
        assert_eq!(dumped.as_class_vec_ref()?.1.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_sleep_negative_contention_and_stop_suspend_other() -> Result<()> {
        let (vm17, thread17) = crate::test::java17_thread().await?;
        // Negative sleep millis -> IllegalArgumentException
        assert!(
            sleep(thread17.clone(), Parameters::new(vec![Value::Long(-1)]))
                .await
                .is_err()
        );
        // Contention monitoring enabled on Java 17 sleep
        vm17.metrics()
            .thread_contention_monitoring_enabled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            sleep(thread17.clone(), Parameters::new(vec![Value::Long(1)])).await?,
            None
        );

        // Stop & suspend & resume another registered thread on Java 17
        let other = create_thread(&vm17).await?;
        let custom_err = thread17
            .object("java/lang/RuntimeException", "", &[] as &[Value])
            .await?;
        assert_eq!(
            stop_0(
                thread17.clone(),
                Parameters::new(vec![other.clone(), custom_err])
            )
            .await?,
            None
        );
        assert_eq!(
            suspend_0(thread17.clone(), Parameters::new(vec![other.clone()])).await?,
            None
        );
        assert_eq!(
            resume_0(thread17, Parameters::new(vec![other])).await?,
            None
        );

        // Negative nanos + contention monitoring + interrupted sleep_nanos_0 on Java 25
        let (vm25, thread25) = crate::test::java25_thread().await?;
        assert!(
            sleep_nanos_0(thread25.clone(), Parameters::new(vec![Value::Long(-5)]))
                .await
                .is_err()
        );
        vm25.metrics()
            .thread_contention_monitoring_enabled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            sleep_nanos_0(thread25.clone(), Parameters::new(vec![Value::Long(100)])).await?,
            None
        );
        thread25.interrupt();
        assert!(
            sleep_nanos_0(thread25, Parameters::new(vec![Value::Long(1_000_000)]))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_start_0_already_started_and_daemon_run() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let t_obj = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        // Already started (eetop != 0) is a no-op
        t_obj.as_object_mut()?.set_value("eetop", Value::Long(42))?;
        assert_eq!(
            start_0(thread.clone(), Parameters::new(vec![t_obj])).await?,
            None
        );

        // Start a real daemon thread (default Thread.run() returns immediately)
        let real_t = vm.object("java/lang/Thread", "", &[] as &[Value]).await?;
        real_t
            .as_object_mut()?
            .set_value("daemon", Value::from(true))?;
        assert_eq!(
            start_0(thread.clone(), Parameters::new(vec![real_t.clone()])).await?,
            None
        );
        // Wait briefly for completion
        for _ in 0..50 {
            if !is_java_thread_alive(&real_t) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!is_java_thread_alive(&real_t));
        Ok(())
    }
}
