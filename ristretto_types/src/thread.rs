use crate::Result;
use crate::frame::Frame;
use crate::metrics::ThreadMetrics;
use crate::monitor::Monitor;
use ristretto_classfile::JavaStr;
use ristretto_classloader::{Class, Method, Value};
use std::sync::Arc;
use std::time::Duration;

/// Snapshot of the current thread's call stack for `AccessController.getStackAccessControlContext()`.
#[derive(Clone, Debug, Default)]
pub struct AccessControlStack {
    /// Frame classes from innermost (top) to outermost (bottom), stopping at any privileged
    /// boundary (inclusive of the privileged caller class for Java <= 11 native `doPrivileged`).
    pub classes: Vec<Arc<Class>>,
    /// Whether a privileged frame (`doPrivileged` / `executePrivileged`) terminated the walk.
    pub is_privileged: bool,
    /// Optional `AccessControlContext` associated with the terminating privileged frame.
    pub privileged_context: Option<Value>,
    /// Optional `java.lang.Class` mirror of the privileged caller (`executePrivileged` local 2 on
    /// Java 17 and 21).
    pub privileged_caller_mirror: Option<Value>,
}

/// RAII guard that pops a pushed privileged frame from the owning thread on drop.
pub struct PrivilegedFrameGuard<'a, T: Thread + ?Sized> {
    thread: &'a T,
    token: usize,
}

impl<T: Thread + ?Sized> std::fmt::Debug for PrivilegedFrameGuard<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivilegedFrameGuard")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl<'a, T: Thread + ?Sized> PrivilegedFrameGuard<'a, T> {
    /// Push a privileged frame boundary onto `thread` and return a guard that pops it on drop.
    pub fn enter(thread: &'a T, caller_class: Option<Arc<Class>>, context: Option<Value>) -> Self {
        let token = thread.push_privileged_frame(caller_class, context);
        Self { thread, token }
    }
}

impl<T: Thread + ?Sized> Drop for PrivilegedFrameGuard<'_, T> {
    fn drop(&mut self) {
        self.thread.pop_privileged_frame(self.token);
    }
}

/// Trait representing a VM thread interface.
pub trait Thread: Send + Sync {
    /// The concrete VM type.
    type Vm: crate::VM;

    /// The concrete stack frame type.
    type Frame: Frame;

    /// Get the identifier of the carrier thread.
    fn id(&self) -> u64;

    /// Get the logical thread identifier used for monitor ownership and locking.
    ///
    /// For platform threads this equals [`Self::id`]. When a virtual thread is mounted on this
    /// carrier via [`Self::set_current_thread`], this returns a distinct identifier tied to that
    /// virtual thread so monitor ownership remains valid across carrier migrations.
    fn logical_thread_id(&self) -> u64 {
        self.id()
    }

    /// Get the virtual machine that owns the thread.
    ///
    /// # Errors
    /// Returns an error if the VM cannot be accessed.
    fn vm(&self) -> Result<Arc<Self::Vm>>;

    /// Lock-free cached `VM::finalization_enabled()` avoiding `Weak<VM>::upgrade()` + `Arc<VM>::drop()`
    /// contention on hot `Object.<init>` / `Object.clone` fast paths.
    fn finalization_enabled(&self) -> bool {
        self.vm()
            .is_ok_and(|vm| crate::vm::VM::finalization_enabled(vm.as_ref()))
    }

    /// Lock-free cached `&MonitorRegistry` avoiding `Weak<VM>::upgrade()` + `Arc<VM>::drop()`
    /// contention on hot `Object.notify` / `Object.notifyAll` / `Object.wait0` fast paths.
    fn monitor_registry(&self) -> Option<&crate::monitor::MonitorRegistry> {
        None
    }

    /// Lock-free cached `&VmMetrics` avoiding `Weak<VM>::upgrade()` + `Arc<VM>::drop()`
    /// contention on hot `Object.wait0` fast paths.
    fn vm_metrics(&self) -> Option<&crate::VmMetrics> {
        None
    }

    /// Lock-free cached `&VmExitState` avoiding `Weak<VM>::upgrade()` and `ResourceManager`
    /// lookups on hot `Object.wait0` fast paths.
    fn vm_exit_state(&self) -> Option<&crate::VmExitState> {
        None
    }

    /// Zero-clone synchronous fast path updating the carrier `java.lang.Thread`'s `threadStatus`
    /// field in place without cloning `Value` or bumping `Arc<GarbageCollector>` refcounts.
    fn set_carrier_thread_status_fast(&self, _status_bits: i32) -> bool {
        false
    }

    /// Lock-free fast check returning whether `poll_thread_control().await` needs to run.
    fn needs_thread_control_poll(&self) -> bool {
        true
    }

    /// Get the name of the thread.
    fn name(&self) -> crate::BoxFuture<'_, String>;

    /// Set the name of the thread.
    fn set_name<'a>(&'a self, name: &'a str) -> crate::BoxFuture<'a, ()>;

    /// Zero-refcount fast path returning the currently mounted logical `java.lang.Thread` object
    /// (`Thread.currentThread()`) when already initialized.
    fn java_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        None
    }

    /// Get the Java object associated with the currently mounted logical thread
    /// (`Thread.currentThread()`).
    fn java_object(&self) -> crate::BoxFuture<'_, Value>;

    /// Set the carrier Java thread object associated with this platform thread.
    fn set_java_object(&self, value: Value) -> crate::BoxFuture<'_, ()>;

    /// Zero-refcount fast path returning the platform carrier `java.lang.Thread` object
    /// (`Thread.currentCarrierThread()`) when already initialized.
    fn carrier_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        None
    }

    /// Get the underlying platform carrier Java thread object (`Thread.currentCarrierThread()`).
    fn carrier_object(&self) -> crate::BoxFuture<'_, Value>;

    /// Set the currently mounted logical Java thread (`Thread.setCurrentThread(Thread)`).
    fn set_current_thread(&self, value: Value) -> crate::BoxFuture<'_, ()>;

    /// Zero-refcount fast path returning the carrier thread's `ScopedValue` cache array
    /// (`Thread.scopedValueCache()`) when uncontended.
    fn scoped_value_cache_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        None
    }

    /// Get the carrier thread's `ScopedValue` cache array (`Thread.scopedValueCache()`).
    fn scoped_value_cache(&self) -> crate::BoxFuture<'_, Value>;

    /// Set the carrier thread's `ScopedValue` cache array (`Thread.setScopedValueCache(Object[])`).
    fn set_scoped_value_cache(&self, value: Value) -> crate::BoxFuture<'_, ()>;

    /// Walk the current thread's call stack to locate the innermost `ScopedValue` snapshot bindings
    /// (`Thread.findScopedValueBindings()`).
    ///
    /// # Errors
    /// Returns an error if the stack cannot be inspected.
    fn find_scoped_value_bindings(&self) -> crate::BoxFuture<'_, Result<Value>>;

    /// Enter or resume a `jdk.internal.vm.Continuation` (`Continuation.enterSpecial`).
    ///
    /// # Errors
    /// Returns an error if the continuation cannot be entered or throws an uncaught exception.
    fn continuation_enter_special(
        &self,
        _continuation: Value,
        _is_continue: bool,
        _is_virtual_thread: bool,
    ) -> crate::BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            Err(crate::JavaError::UnsatisfiedLinkError(
                "jdk.internal.vm.Continuation.enterSpecial(Ljdk/internal/vm/Continuation;ZZ)V"
                    .to_string(),
            )
            .into())
        })
    }

    /// Attempt to yield the innermost mounted continuation (`Continuation.doYield`).
    ///
    /// Returns `Ok(pinned_reason)` if pinned (non-zero), or `Err(Error::ContinuationYield)` to
    /// signal the trampoline to freeze and unmount the continuation.
    ///
    /// # Errors
    /// Returns `Error::ContinuationYield` when unpinned, or an error if no continuation is mounted.
    fn continuation_do_yield(&self) -> Result<i32> {
        Err(crate::JavaError::UnsatisfiedLinkError(
            "jdk.internal.vm.Continuation.doYield()I".to_string(),
        )
        .into())
    }

    /// Pin the current carrier thread's continuation (`Continuation.pin`).
    ///
    /// # Errors
    /// Returns an error on pin count overflow.
    fn continuation_pin(&self) -> Result<()> {
        Err(crate::JavaError::UnsatisfiedLinkError(
            "jdk.internal.vm.Continuation.pin()V".to_string(),
        )
        .into())
    }

    /// Unpin the current carrier thread's continuation (`Continuation.unpin`).
    ///
    /// # Errors
    /// Returns `IllegalStateException` if the thread is not pinned.
    fn continuation_unpin(&self) -> Result<()> {
        Err(crate::JavaError::UnsatisfiedLinkError(
            "jdk.internal.vm.Continuation.unpin()V".to_string(),
        )
        .into())
    }

    /// Return the pinned reason code (`0` = not pinned, `2` = critical section, `3` = native,
    /// `4` = monitor) for the given continuation scope (`Continuation.isPinned0`).
    fn continuation_is_pinned(&self, _scope: &Value) -> i32 {
        0
    }

    /// Return the frozen frames of an unmounted `jdk.internal.vm.Continuation`, bottom-to-top.
    ///
    /// # Errors
    /// Returns an error if the continuation registry cannot be accessed.
    fn continuation_frames(
        &self,
        _continuation: &Value,
    ) -> crate::BoxFuture<'_, Result<Vec<Arc<Self::Frame>>>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    /// Return stack frames bounded by the active continuation scope (or the innermost virtual thread
    /// continuation when `scope` is `None`), bottom-to-top.
    ///
    /// # Errors
    /// Returns an error if the frames cannot be accessed.
    fn frames_for_current_continuation<'a>(
        &'a self,
        _scope: Option<&'a Value>,
    ) -> crate::BoxFuture<'a, Result<Vec<Arc<Self::Frame>>>> {
        self.frames()
    }

    /// Synchronously captures raw `(Class, Method, program_counter)` frames bounded by the
    /// innermost virtual-thread continuation (bottom-to-top) without allocating `Arc<Frame>`
    /// wrappers. Returns `None` if unsupported by this thread implementation.
    #[expect(
        clippy::type_complexity,
        reason = "compact raw (Class, Method, pc) frame tuple for zero-Arc backtrace capture"
    )]
    fn capture_backtrace_frames_sync(&self) -> Option<Vec<(Arc<Class>, Arc<Method>, usize)>> {
        None
    }

    /// Attempt to unmount the currently mounted unpinned JDK 25 virtual thread for `Object.wait0`.
    ///
    /// Returns `Err(Error::ContinuationPreempt { advance_void_call: true })` if the virtual thread
    /// was transitioned to `WAITING`/`TIMED_WAITING` and should unmount, or `Ok(false)` to fall
    /// back to normal carrier monitor wait.
    ///
    /// # Errors
    /// Returns `Error::ContinuationPreempt` on unmount or `IllegalMonitorStateException` if the
    /// monitor is not owned by the current logical thread.
    fn try_unmount_for_wait(
        &self,
        _monitor: Arc<Monitor>,
        _millis: i64,
    ) -> crate::BoxFuture<'_, Result<bool>> {
        Box::pin(std::future::ready(Ok(false)))
    }

    /// Get the call stack frames.
    ///
    /// # Errors
    /// Returns an error if the frames cannot be accessed.
    fn frames(&self) -> crate::BoxFuture<'_, Result<Vec<Arc<Self::Frame>>>>;

    /// Capture the current thread's access-control stack snapshot for
    /// `AccessController.getStackAccessControlContext()`.
    ///
    /// # Errors
    /// Returns an error if the stack cannot be inspected.
    fn access_control_stack(&self) -> Result<AccessControlStack> {
        Ok(AccessControlStack::default())
    }

    /// Push a native privileged frame boundary (Java <= 11 `AccessController.doPrivileged` or
    /// VM-internal privileged operations) onto this thread's privileged stack, returning a token
    /// for [`Self::pop_privileged_frame`].
    fn push_privileged_frame(
        &self,
        _caller_class: Option<Arc<Class>>,
        _context: Option<Value>,
    ) -> usize {
        0
    }

    /// Pop the privileged frame boundary identified by `token`.
    fn pop_privileged_frame(&self, _token: usize) {}

    /// Return the frame index of the innermost active privileged boundary (`doPrivileged` or
    /// `executePrivileged`) within the current continuation/thread stack, if any.
    fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        None
    }

    /// Interrupt the thread.
    fn interrupt(&self);

    /// Check if the thread is interrupted.
    fn is_interrupted(&self, clear_interrupt: bool) -> bool;

    /// Optional notification channel woken immediately when this thread is interrupted or stopped,
    /// allowing `Object.wait` to avoid per-wait Tokio timer wheel polling.
    fn interrupt_notify(&self) -> Option<&tokio::sync::Notify> {
        None
    }

    /// Sleep the thread for the specified duration.
    /// Returns `true` if the sleep was interrupted.
    fn sleep(&self, duration: Duration) -> crate::BoxFuture<'_, bool>;

    /// Park the thread.
    ///
    /// # Errors
    /// Returns an error if the thread cannot be parked.
    fn park(&self, is_absolute: bool, time: u64) -> crate::BoxFuture<'_, Result<()>>;

    /// Unpark the thread.
    fn unpark(&self);

    /// Request asynchronous delivery of `throwable` on this thread (`Thread.stop0`).
    fn request_stop(&self, _throwable: Value) {}

    /// Return `true` if a stop throwable is pending delivery on this thread.
    fn has_pending_stop(&self) -> bool {
        false
    }

    /// Suspend execution of this thread until resumed (`Thread.suspend0`).
    fn suspend_thread(&self) {}

    /// Resume execution of a suspended thread (`Thread.resume0`).
    fn resume_thread(&self) {}

    /// Poll pending thread-control events (suspension or asynchronous stop) at a safepoint.
    ///
    /// # Errors
    /// Returns `Error::Throwable` if a pending stop throwable is delivered.
    fn poll_thread_control(&self) -> crate::BoxFuture<'_, Result<()>> {
        Box::pin(std::future::ready(Ok(())))
    }

    /// Load, link, and initialize a class by name.
    ///
    /// # Errors
    /// Returns an error if the class cannot be loaded.
    fn class<'a>(&'a self, class_name: &'a str) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Load, link, and initialize a class by name from a `JavaStr` reference.
    ///
    /// This avoids the need for callers to manually convert `&JavaStr` to `&str` via
    /// `to_str_lossy()`. The conversion is handled internally.
    ///
    /// # Errors
    /// Returns an error if the class cannot be loaded.
    fn class_java_str<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Load and link a class by name without initializing it.
    ///
    /// # Errors
    /// Returns an error if the class cannot be loaded.
    fn load_and_link_class<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Link a specific class definition, optionally initializing it, without resolving its name.
    ///
    /// # Errors
    /// Returns an error if linking or initialization fails.
    fn resolve_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
        initialize: bool,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Verify a class's bytecode if verification is enabled and it has not yet been verified.
    ///
    /// # Errors
    /// Returns an error (such as `VerifyError`) if bytecode verification fails.
    fn verify_class<'a>(&'a self, _class: &'a Arc<Class>) -> crate::BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Resolve a symbolic class reference using its referring class's defining loader.
    ///
    /// # Errors
    /// Returns an error if the referenced class cannot be loaded or linked.
    fn load_referenced_class<'a>(
        &'a self,
        caller: &'a Arc<Class>,
        name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Register a class with the class loader.
    ///
    /// # Errors
    /// Returns an error if the class cannot be registered.
    fn register_class(&self, class: Arc<Class>) -> crate::BoxFuture<'_, Result<()>>;

    /// Resolve a method by class name and signature, then dispatch instance methods on the receiver.
    /// Static methods, constructors, and private methods execute their resolved declaration.
    ///
    /// # Errors
    /// Returns an error if the method cannot be invoked.
    fn invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>>;

    /// Invoke a method, returning an error if no value is returned.
    ///
    /// # Errors
    /// Returns an error if the method cannot be invoked or returns no value.
    fn try_invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>>;

    /// Execute a method on a class.
    ///
    /// # Errors
    /// Returns an error if the method cannot be executed.
    fn execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>>;

    /// Execute a method, returning an error if no value is returned.
    ///
    /// # Errors
    /// Returns an error if the method cannot be executed or returns no value.
    fn try_execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>>;

    /// Create a new VM object by invoking a constructor.
    ///
    /// # Errors
    /// Returns an error if the object cannot be created.
    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>>;

    /// Intern a string, returning the associated Java String value.
    ///
    /// # Errors
    /// Returns an error if the string cannot be interned.
    fn intern_string<'a>(&'a self, string: &'a str) -> crate::BoxFuture<'a, Result<Value>>;

    /// Run registered instrumentation `ClassFileTransformer` chains on class file bytes.
    ///
    /// Returns `(transformed_bytes, retransform_base_bytes)` where `retransform_base_bytes`
    /// captures the bytes after non-retransformable transformers on initial load.
    ///
    /// # Errors
    /// Returns an error if a transformer throws an uncaught error or VM execution fails.
    fn transform_class_file_bytes<'a>(
        &'a self,
        request: crate::ClassTransformRequest<'a>,
    ) -> crate::BoxFuture<'a, Result<(Vec<u8>, Vec<u8>)>> {
        Box::pin(async move {
            let bytes = request.classfile_buffer;
            Ok((bytes.clone(), bytes))
        })
    }

    /// Atomically redefine one or more loaded classes via `Instrumentation.redefineClasses`.
    ///
    /// # Errors
    /// Returns an error if validation, verification, or redefinition fails.
    fn redefine_classes(
        &self,
        _agent_handle: i64,
        _definitions: Vec<(Arc<Class>, Vec<u8>)>,
    ) -> crate::BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(crate::JavaError::UnsupportedOperationException(
                "redefineClasses is not supported".to_string(),
            )
            .into())
        })
    }

    /// Atomically retransform one or more loaded classes via `Instrumentation.retransformClasses`.
    ///
    /// # Errors
    /// Returns an error if validation, transformation, verification, or redefinition fails.
    fn retransform_classes(
        &self,
        _agent_handle: i64,
        _classes: Vec<Arc<Class>>,
    ) -> crate::BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(crate::JavaError::UnsupportedOperationException(
                "retransformClasses is not supported".to_string(),
            )
            .into())
        })
    }

    /// Load and start an instrumentation agent from a JAR file.
    ///
    /// # Errors
    /// Returns an error if the JAR cannot be opened, has no agent class, or throws during startup.
    fn load_agent<'a>(
        &'a self,
        _jar_path: &'a str,
        _options: Option<&'a str>,
        _is_dynamic: bool,
    ) -> crate::BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(crate::Error::InternalError(
                "loadAgent is not supported".to_string(),
            ))
        })
    }

    /// Invalidate cached method/JIT resolutions (e.g. after native method prefix changes).
    ///
    /// # Errors
    /// Returns an error if the VM cannot be accessed.
    fn invalidate_method_caches(&self) -> Result<()> {
        Ok(())
    }

    /// Execute a blocking native operation detached from the GC safepoint protocol.
    ///
    /// Used by FFM downcalls with `needs_transition == true` so GC safepoints never stall
    /// waiting on threads executing foreign C code.
    fn detach_gc_scope(&self, f: &mut dyn FnMut()) {
        f();
    }

    /// Get per-thread contention, lock wait, and CPU telemetry metrics.
    fn metrics(&self) -> &ThreadMetrics;

    /// Get cumulative heap bytes allocated by this thread.
    fn allocated_bytes(&self) -> u64 {
        0
    }

    /// Snapshot monitors currently held by this thread as `(monitor_id, object_value, stack_depth)`.
    ///
    /// `stack_depth` is 0-indexed from the top of the Java call stack (matching
    /// `java.lang.management.MonitorInfo.getLockedStackDepth()`), or `-1` if unknown.
    fn held_monitors(&self) -> Vec<(i64, Value, i32)> {
        Vec::new()
    }
}

/// Blanket implementation of Thread for `Arc<T>` where `T: Thread`.
impl<T: Thread> Thread for Arc<T> {
    type Vm = T::Vm;
    type Frame = T::Frame;

    fn id(&self) -> u64 {
        (**self).id()
    }

    fn logical_thread_id(&self) -> u64 {
        (**self).logical_thread_id()
    }

    fn vm(&self) -> Result<Arc<Self::Vm>> {
        (**self).vm()
    }

    fn finalization_enabled(&self) -> bool {
        (**self).finalization_enabled()
    }

    fn monitor_registry(&self) -> Option<&crate::monitor::MonitorRegistry> {
        (**self).monitor_registry()
    }

    fn vm_metrics(&self) -> Option<&crate::VmMetrics> {
        (**self).vm_metrics()
    }

    fn vm_exit_state(&self) -> Option<&crate::VmExitState> {
        (**self).vm_exit_state()
    }

    fn set_carrier_thread_status_fast(&self, status_bits: i32) -> bool {
        (**self).set_carrier_thread_status_fast(status_bits)
    }

    fn needs_thread_control_poll(&self) -> bool {
        (**self).needs_thread_control_poll()
    }

    fn name(&self) -> crate::BoxFuture<'_, String> {
        (**self).name()
    }

    fn set_name<'a>(&'a self, name: &'a str) -> crate::BoxFuture<'a, ()> {
        (**self).set_name(name)
    }

    fn java_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        (**self).java_object_fast_return()
    }

    fn java_object(&self) -> crate::BoxFuture<'_, Value> {
        (**self).java_object()
    }

    fn set_java_object(&self, value: Value) -> crate::BoxFuture<'_, ()> {
        (**self).set_java_object(value)
    }

    fn carrier_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        (**self).carrier_object_fast_return()
    }

    fn carrier_object(&self) -> crate::BoxFuture<'_, Value> {
        (**self).carrier_object()
    }

    fn set_current_thread(&self, value: Value) -> crate::BoxFuture<'_, ()> {
        (**self).set_current_thread(value)
    }

    fn scoped_value_cache_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        (**self).scoped_value_cache_fast_return()
    }

    fn scoped_value_cache(&self) -> crate::BoxFuture<'_, Value> {
        (**self).scoped_value_cache()
    }

    fn set_scoped_value_cache(&self, value: Value) -> crate::BoxFuture<'_, ()> {
        (**self).set_scoped_value_cache(value)
    }

    fn find_scoped_value_bindings(&self) -> crate::BoxFuture<'_, Result<Value>> {
        (**self).find_scoped_value_bindings()
    }

    fn continuation_enter_special(
        &self,
        continuation: Value,
        is_continue: bool,
        is_virtual_thread: bool,
    ) -> crate::BoxFuture<'_, Result<()>> {
        (**self).continuation_enter_special(continuation, is_continue, is_virtual_thread)
    }

    fn continuation_do_yield(&self) -> Result<i32> {
        (**self).continuation_do_yield()
    }

    fn continuation_pin(&self) -> Result<()> {
        (**self).continuation_pin()
    }

    fn continuation_unpin(&self) -> Result<()> {
        (**self).continuation_unpin()
    }

    fn continuation_is_pinned(&self, scope: &Value) -> i32 {
        (**self).continuation_is_pinned(scope)
    }

    fn continuation_frames(
        &self,
        continuation: &Value,
    ) -> crate::BoxFuture<'_, Result<Vec<Arc<Self::Frame>>>> {
        (**self).continuation_frames(continuation)
    }

    fn frames_for_current_continuation<'a>(
        &'a self,
        scope: Option<&'a Value>,
    ) -> crate::BoxFuture<'a, Result<Vec<Arc<Self::Frame>>>> {
        (**self).frames_for_current_continuation(scope)
    }

    fn capture_backtrace_frames_sync(&self) -> Option<Vec<(Arc<Class>, Arc<Method>, usize)>> {
        (**self).capture_backtrace_frames_sync()
    }

    fn try_unmount_for_wait(
        &self,
        monitor: Arc<Monitor>,
        millis: i64,
    ) -> crate::BoxFuture<'_, Result<bool>> {
        (**self).try_unmount_for_wait(monitor, millis)
    }

    fn frames(&self) -> crate::BoxFuture<'_, Result<Vec<Arc<Self::Frame>>>> {
        (**self).frames()
    }

    fn access_control_stack(&self) -> Result<AccessControlStack> {
        (**self).access_control_stack()
    }

    fn push_privileged_frame(
        &self,
        caller_class: Option<Arc<Class>>,
        context: Option<Value>,
    ) -> usize {
        (**self).push_privileged_frame(caller_class, context)
    }

    fn pop_privileged_frame(&self, token: usize) {
        (**self).pop_privileged_frame(token);
    }

    fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        (**self).innermost_privileged_frame_depth()
    }

    fn interrupt(&self) {
        (**self).interrupt();
    }

    fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        (**self).is_interrupted(clear_interrupt)
    }

    fn interrupt_notify(&self) -> Option<&tokio::sync::Notify> {
        (**self).interrupt_notify()
    }

    fn sleep(&self, duration: Duration) -> crate::BoxFuture<'_, bool> {
        (**self).sleep(duration)
    }

    fn park(&self, is_absolute: bool, time: u64) -> crate::BoxFuture<'_, Result<()>> {
        (**self).park(is_absolute, time)
    }

    fn unpark(&self) {
        (**self).unpark();
    }

    fn request_stop(&self, throwable: Value) {
        (**self).request_stop(throwable);
    }

    fn has_pending_stop(&self) -> bool {
        (**self).has_pending_stop()
    }

    fn suspend_thread(&self) {
        (**self).suspend_thread();
    }

    fn resume_thread(&self) {
        (**self).resume_thread();
    }

    fn poll_thread_control(&self) -> crate::BoxFuture<'_, Result<()>> {
        (**self).poll_thread_control()
    }

    fn class<'a>(&'a self, class_name: &'a str) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).class(class_name)
    }

    fn class_java_str<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).class_java_str(class_name)
    }

    fn load_and_link_class<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).load_and_link_class(class_name)
    }

    fn register_class(&self, class: Arc<Class>) -> crate::BoxFuture<'_, Result<()>> {
        (**self).register_class(class)
    }

    fn load_referenced_class<'a>(
        &'a self,
        caller: &'a Arc<Class>,
        name: &'a JavaStr,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).load_referenced_class(caller, name)
    }

    fn resolve_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
        initialize: bool,
    ) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).resolve_class(class, initialize)
    }

    fn verify_class<'a>(&'a self, class: &'a Arc<Class>) -> crate::BoxFuture<'a, Result<()>> {
        (**self).verify_class(class)
    }

    fn invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>> {
        (**self).invoke(class, method, parameters)
    }

    fn try_invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).try_invoke(class, method, parameters)
    }

    fn execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>> {
        (**self).execute(class, method, parameters)
    }

    fn try_execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).try_execute(class, method, parameters)
    }

    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).object(class_name, descriptor, parameters)
    }

    fn intern_string<'a>(&'a self, string: &'a str) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).intern_string(string)
    }

    fn transform_class_file_bytes<'a>(
        &'a self,
        request: crate::ClassTransformRequest<'a>,
    ) -> crate::BoxFuture<'a, Result<(Vec<u8>, Vec<u8>)>> {
        (**self).transform_class_file_bytes(request)
    }

    fn redefine_classes(
        &self,
        agent_handle: i64,
        definitions: Vec<(Arc<Class>, Vec<u8>)>,
    ) -> crate::BoxFuture<'_, Result<()>> {
        (**self).redefine_classes(agent_handle, definitions)
    }

    fn retransform_classes(
        &self,
        agent_handle: i64,
        classes: Vec<Arc<Class>>,
    ) -> crate::BoxFuture<'_, Result<()>> {
        (**self).retransform_classes(agent_handle, classes)
    }

    fn load_agent<'a>(
        &'a self,
        jar_path: &'a str,
        options: Option<&'a str>,
        is_dynamic: bool,
    ) -> crate::BoxFuture<'a, Result<()>> {
        (**self).load_agent(jar_path, options, is_dynamic)
    }

    fn invalidate_method_caches(&self) -> Result<()> {
        (**self).invalidate_method_caches()
    }

    fn detach_gc_scope(&self, f: &mut dyn FnMut()) {
        (**self).detach_gc_scope(f);
    }

    fn metrics(&self) -> &ThreadMetrics {
        (**self).metrics()
    }

    fn allocated_bytes(&self) -> u64 {
        (**self).allocated_bytes()
    }

    fn held_monitors(&self) -> Vec<(i64, Value, i32)> {
        (**self).held_monitors()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VM;
    use crate::test_utils;
    use ristretto_classfile::JAVA_17;

    #[tokio::test]
    async fn test_thread_without_continuations_uses_carrier_frames_and_waits() -> Result<()> {
        let thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let frame = Arc::new(test_utils::MockFrame::new(
            test_utils::class("FrameOwner", &[])?,
            test_utils::method("run", "()V"),
            12,
        ));
        thread.push_frame(frame.clone());
        let scope = Value::Object(None);
        assert_eq!(thread.continuation_is_pinned(&scope), 0);
        assert!(thread.continuation_frames(&scope).await?.is_empty());
        for scope in [None, Some(&scope)] {
            let frames = thread.frames_for_current_continuation(scope).await?;
            assert_eq!(frames.len(), 1);
            assert!(Arc::ptr_eq(frames.first().expect("carrier frame"), &frame));
        }
        assert!(
            !thread
                .try_unmount_for_wait(Arc::new(Monitor::new()), 1)
                .await?
        );
        for (method, error) in [
            (
                "enterSpecial(Ljdk/internal/vm/Continuation;ZZ)V",
                thread
                    .continuation_enter_special(scope, false, true)
                    .await
                    .unwrap_err(),
            ),
            ("doYield()I", thread.continuation_do_yield().unwrap_err()),
            ("pin()V", thread.continuation_pin().unwrap_err()),
            ("unpin()V", thread.continuation_unpin().unwrap_err()),
        ] {
            assert!(matches!(error, crate::Error::JavaError(
                crate::JavaError::UnsatisfiedLinkError(message)
            ) if message == format!("jdk.internal.vm.Continuation.{method}")));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_thread_without_instrumentation_preserves_class_bytes() -> Result<()> {
        let thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let null = Value::Object(None);
        let bytes = vec![0xca, 0xfe, 0xba, 0xbe];
        for is_retransform in [false, true] {
            let (transformed, retransform_base) = thread
                .transform_class_file_bytes(crate::ClassTransformRequest {
                    class_loader: &null,
                    module: &null,
                    class_name: "Test",
                    class_being_redefined: &null,
                    protection_domain: &null,
                    classfile_buffer: bytes.clone(),
                    is_retransform,
                })
                .await?;
            assert_eq!(transformed, bytes);
            assert_eq!(retransform_base, bytes);
        }
        let class = test_utils::class("Test", &[])?;
        for error in [
            thread
                .redefine_classes(1, vec![(class.clone(), bytes)])
                .await
                .unwrap_err(),
            thread
                .retransform_classes(1, vec![class])
                .await
                .unwrap_err(),
        ] {
            assert!(matches!(
                error,
                crate::Error::JavaError(crate::JavaError::UnsupportedOperationException(_))
            ));
        }
        assert!(matches!(thread.load_agent("agent.jar", None, true).await,
            Err(crate::Error::InternalError(message)) if message.contains("loadAgent")));
        Ok(())
    }

    #[tokio::test]
    async fn test_arc_thread_delegates_to_inner_thread() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let inner = test_utils::MockThread::new_with_id(vm, 123);
        let thread: Arc<test_utils::MockThread> = inner;
        let thread_ref: &dyn Thread<Vm = test_utils::MockVm, Frame = test_utils::MockFrame> =
            &thread;

        assert_eq!(thread_ref.id(), 123);
        assert_eq!(thread_ref.logical_thread_id(), 123);
        assert_eq!(thread_ref.vm()?.java_version(), "mock-java");
        thread_ref.set_name("arc-thread").await;
        assert_eq!(thread_ref.name().await, "arc-thread");
        thread_ref.set_java_object(Value::Int(1)).await;
        assert_eq!(thread_ref.java_object().await, Value::Int(1));
        assert_eq!(thread_ref.carrier_object().await, Value::Int(1));
        thread_ref.set_current_thread(Value::Int(2)).await;
        assert_eq!(thread_ref.java_object().await, Value::Int(2));
        assert_eq!(thread_ref.carrier_object().await, Value::Int(1));
        thread_ref.set_scoped_value_cache(Value::Int(9)).await;
        assert_eq!(thread_ref.scoped_value_cache().await, Value::Int(9));
        assert_eq!(
            thread_ref.find_scoped_value_bindings().await?,
            Value::Object(None)
        );
        assert!(thread_ref.frames().await?.is_empty());
        assert_eq!(thread_ref.access_control_stack()?.classes.len(), 0);
        let priv_token = thread_ref.push_privileged_frame(None, None);
        assert_eq!(priv_token, 0);
        thread_ref.pop_privileged_frame(priv_token);
        assert_eq!(thread_ref.innermost_privileged_frame_depth(), None);
        thread_ref.interrupt();
        assert!(thread_ref.is_interrupted(false));
        assert!(thread_ref.sleep(Duration::from_millis(0)).await);
        thread_ref.park(false, 0).await?;
        thread_ref.unpark();
        let class = thread_ref.class("java/lang/Object").await?;
        let java_str = JavaStr::try_from_str("java/lang/Object")?;
        assert_eq!(
            thread_ref.class_java_str(java_str).await?.name(),
            class.name()
        );
        assert_eq!(
            thread_ref.load_and_link_class(java_str).await?.name(),
            class.name()
        );
        thread_ref.register_class(class.clone()).await?;
        assert_eq!(
            thread_ref
                .invoke("Owner", "method", &[Value::Int(2)])
                .await?
                .expect("invoke value"),
            Value::Int(2)
        );
        assert_eq!(
            thread_ref
                .try_invoke("Owner", "method", &[Value::Int(3)])
                .await?,
            Value::Int(3)
        );
        let method = test_utils::method("run", "()V");
        assert_eq!(
            thread_ref
                .execute(&class, &method, &[Value::Int(4)])
                .await?
                .expect("execute value"),
            Value::Int(4)
        );
        assert_eq!(
            thread_ref
                .try_execute(&class, &method, &[Value::Int(5)])
                .await?,
            Value::Int(5)
        );
        assert!(
            thread_ref
                .object("java/lang/Object", "()V", &[])
                .await?
                .is_object()
        );
        assert!(thread_ref.intern_string("value").await?.is_object());
        Ok(())
    }

    #[tokio::test]
    async fn test_arc_thread_default_control_and_privileged_guard() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread: Arc<test_utils::MockThread> = test_utils::MockThread::new_with_id(vm, 456);
        let thread_ref: &dyn Thread<Vm = test_utils::MockVm, Frame = test_utils::MockFrame> =
            &thread;
        let class = thread_ref.class("java/lang/Object").await?;
        let java_str = JavaStr::try_from_str("java/lang/Object")?;

        assert!(thread_ref.java_object_fast_return().is_none());
        assert!(thread_ref.carrier_object_fast_return().is_none());
        assert!(thread_ref.scoped_value_cache_fast_return().is_none());
        thread_ref.request_stop(Value::Object(None));
        assert!(!thread_ref.has_pending_stop());
        thread_ref.suspend_thread();
        thread_ref.resume_thread();
        thread_ref.poll_thread_control().await?;
        assert_eq!(
            thread_ref
                .load_referenced_class(&class, java_str)
                .await?
                .name(),
            class.name()
        );
        assert_eq!(
            thread_ref.resolve_class(&class, false).await?.name(),
            class.name()
        );
        thread_ref.verify_class(&class).await?;
        thread_ref.invalidate_method_caches()?;
        let mut ran = false;
        thread_ref.detach_gc_scope(&mut || ran = true);
        assert!(ran);
        assert!(thread_ref.metrics().waiting_monitor().is_none());
        assert_eq!(thread_ref.logical_thread_id(), thread_ref.id());
        assert_eq!(thread_ref.allocated_bytes(), 0);
        assert_eq!(thread_ref.held_monitors(), Vec::<(i64, Value, i32)>::new());

        let scope = Value::Object(None);
        assert_eq!(thread_ref.continuation_is_pinned(&scope), 0);
        assert!(thread_ref.continuation_frames(&scope).await?.is_empty());
        assert!(
            thread_ref
                .frames_for_current_continuation(None)
                .await?
                .is_empty()
        );
        assert!(
            !thread_ref
                .try_unmount_for_wait(Arc::new(Monitor::new()), 0)
                .await?
        );
        assert!(
            thread_ref
                .continuation_enter_special(scope, false, false)
                .await
                .is_err()
        );
        assert!(thread_ref.continuation_do_yield().is_err());
        assert!(thread_ref.continuation_pin().is_err());
        assert!(thread_ref.continuation_unpin().is_err());

        let null = Value::Object(None);
        let (t_bytes, b_bytes) = thread_ref
            .transform_class_file_bytes(crate::ClassTransformRequest {
                class_loader: &null,
                module: &null,
                class_name: "Test",
                class_being_redefined: &null,
                protection_domain: &null,
                classfile_buffer: vec![1, 2],
                is_retransform: false,
            })
            .await?;
        assert_eq!(t_bytes, vec![1, 2]);
        assert_eq!(b_bytes, vec![1, 2]);
        assert!(thread_ref.redefine_classes(1, Vec::new()).await.is_err());
        assert!(thread_ref.retransform_classes(1, Vec::new()).await.is_err());
        assert!(thread_ref.load_agent("a.jar", None, false).await.is_err());

        let guard = PrivilegedFrameGuard::enter(thread_ref, Some(class), None);
        assert!(format!("{guard:?}").contains("PrivilegedFrameGuard"));
        drop(guard);
        Ok(())
    }
}
