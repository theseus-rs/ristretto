#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
use super::DeoptFrameInput;
use super::debug::DebugStepOutcome;
use super::{
    ActiveFrame, DispatchResult, ExecutionBoundary, InterpreterExit, MonitorGuard,
    NativeReentryGuard, RestoredActiveFrameGuard, StackEntry, Thread,
};
use crate::Error::InternalError;
#[cfg(not(target_family = "wasm"))]
use crate::JavaError::StackOverflowError;
#[cfg(target_family = "wasm")]
use crate::JavaError::{StackOverflowError, UnsatisfiedLinkError};
use crate::frame::{
    BatchExit, CallParameters, ExecutionResult, FrameState, INSTRUCTION_BATCH_SIZE, MethodCall,
};
use crate::java_object::JavaObject;
use crate::rust_value::process_values;
use crate::{Frame, IntrinsicMethod, Result, RustValue, VM};
use ristretto_classfile::{CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, MethodAccessFlags};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Class, Method, Object, Value};
use ristretto_intrinsics::get_monitor_id;
use ristretto_types::VM as _;
use ristretto_types::method_resolution;
use ristretto_types::native_memory::ScopedAccess;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tracing::{Level, debug, event_enabled};

#[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
// Leave headroom for Java StackOverflowError construction and unwinding before hitting the
// Rust native stack guard page.
const NATIVE_STACK_RED_ZONE: usize = 512 * 1024;

#[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
// Tighter native stack red zone allowed while constructing/unwinding a StackOverflowError.
const NATIVE_STACK_RESERVE_RED_ZONE: usize = 128 * 1024;

/// Maximum nested native-to-Java `Thread::execute` re-entries allowed outside compiled frames.
///
/// Bounds recursive reflective/method-handle chains (JVMS §2.5.6) consistently across OS thread
/// stack sizes while leaving ample headroom for deep reflection/DI graphs such as Spring Boot.
const MAX_NATIVE_REENTRY_DEPTH: usize = 512;

/// Additional native re-entry depth reserved while constructing and unwinding `StackOverflowError`.
const NATIVE_REENTRY_RESERVE_DEPTH: usize = 64;

/// Caller frame state passed to method dispatch, either leased from `Thread.stack` (`Active`)
/// or standalone (`State`, used by unit tests).
enum CallerFrame<'a, 'b> {
    Active(&'a mut ActiveFrame<'b>),
    State(&'a mut FrameState),
}

impl<'b> CallerFrame<'_, 'b> {
    fn state(&self) -> &FrameState {
        match self {
            Self::Active(active) => &active.state,
            Self::State(state) => state,
        }
    }

    fn state_mut(&mut self) -> &mut FrameState {
        match self {
            Self::Active(active) => &mut active.state,
            Self::State(state) => state,
        }
    }

    fn restore(&mut self) -> Option<RestoredActiveFrameGuard<'_, 'b>> {
        match self {
            Self::Active(active) => Some(RestoredActiveFrameGuard::enter(active)),
            Self::State(_) => None,
        }
    }
}

impl Thread {
    /// Resolve and invoke a method. Instance methods dispatch on the first parameter's run-time
    /// class; private methods, constructors, and static methods execute their resolved declaration.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Option<Value>>
    where
        C: AsRef<str> + Send + Sync,
        M: AsRef<str> + Send + Sync,
    {
        let class = self.class(class).await?;
        let method = method.as_ref();
        let (name, descriptor) = method
            .find('(')
            .and_then(|index| method.split_at_checked(index))
            .unwrap_or(("", method));
        let resolved = class.resolve_method(name, descriptor)?;
        let parameters = process_values(self, parameters).await?;
        let target = if resolved.method.is_static()
            || name == CONSTRUCTOR_NAME
            || name == CLASS_INITIALIZER_NAME
        {
            resolved
        } else {
            let receiver = parameters
                .first()
                .ok_or_else(|| InternalError("Missing receiver".into()))?;
            let receiver_class = method_resolution::receiver_class(self, receiver).await?;
            receiver_class.select_concrete_method(&resolved)?
        };
        self.execute(&target.declaring_class, &target.method, &parameters)
            .await
    }

    /// Invoke a method.  To invoke a method on an object reference, the object reference must be
    /// the first parameter in the parameters vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn try_invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Send + Sync,
        M: AsRef<str> + Send + Sync,
    {
        let Some(value) = self.invoke(class, method, parameters).await? else {
            return Err(InternalError("No return value".into()));
        };
        Ok(value)
    }

    /// Acquire the monitor for an `ACC_SYNCHRONIZED` method. For instance methods, locks on `this`
    /// (first parameter). For static methods, locks on the class object.
    async fn acquire_sync_monitor(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[Value],
    ) -> Result<MonitorGuard> {
        if !method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
        {
            return Ok(MonitorGuard::default());
        }
        let owner = if method.is_static() {
            let mirror = match class.object()? {
                Some(mirror) => mirror,
                None => Box::pin(class.to_object(self)).await?,
            };
            let Value::Object(Some(reference)) = mirror else {
                return Err(InternalError(
                    "Invalid synchronized class mirror".to_owned(),
                ));
            };
            reference.rooted_clone()
        } else if let Some(Value::Object(Some(reference))) = parameters.first() {
            reference.rooted_clone()
        } else {
            return Ok(MonitorGuard::default());
        };
        let Some(id) = get_monitor_id(&owner) else {
            return Ok(MonitorGuard::default());
        };
        let (monitor, track_time) = {
            let vm = self.vm()?;
            let monitor = vm.monitor_registry().monitor(id);
            let track_time = ristretto_types::VM::metrics(&*vm)
                .thread_contention_monitoring_enabled
                .load(Ordering::Relaxed);
            (monitor, track_time)
        };
        let logical_id = self.logical_thread_id();
        if !monitor.try_acquire(logical_id)? && !self.try_preempt_for_monitor(&monitor).await? {
            struct SyncBlockedGuard<'a> {
                carrier: Value,
                metrics: &'a ristretto_types::ThreadMetrics,
                track_time: bool,
                started_at: Option<std::time::Instant>,
            }
            impl Drop for SyncBlockedGuard<'_> {
                fn drop(&mut self) {
                    let _ = ristretto_intrinsics::java::lang::thread::set_thread_status(
                        &self.carrier,
                        ristretto_intrinsics::java::lang::thread::ThreadState::RUNNABLE,
                    );
                    self.metrics.clear_waiting_monitor();
                    let elapsed_ns = self.started_at.map_or(0, |s| {
                        u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
                    });
                    self.metrics.record_blocked(elapsed_ns, self.track_time);
                }
            }
            let carrier = self.carrier_object().await;
            let _ = ristretto_intrinsics::java::lang::thread::set_thread_status(
                &carrier,
                ristretto_intrinsics::java::lang::thread::ThreadState::BLOCKED,
            );
            self.metrics
                .set_waiting_monitor(id, Value::Object(Some(owner.rooted_clone())), true);
            let _guard = SyncBlockedGuard {
                carrier,
                metrics: &self.metrics,
                track_time,
                started_at: if track_time {
                    ristretto_types::metrics::monotonic_now()
                } else {
                    None
                },
            };
            monitor.acquire(logical_id).await?;
        }
        Ok(MonitorGuard::held(
            id,
            monitor,
            logical_id,
            Value::Object(Some(owner)),
        ))
    }

    #[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
    fn check_native_stack(&self, class: &Class, method: &Method) -> Result<()> {
        let red_zone = if self.stack.read().overflow_reserve_depth > 0 {
            NATIVE_STACK_RESERVE_RED_ZONE
        } else {
            NATIVE_STACK_RED_ZONE
        };
        if stacker::remaining_stack().is_some_and(|remaining| remaining < red_zone) {
            return Err(StackOverflowError(
                [class.name(), ".", method.name(), method.descriptor()].concat(),
            )
            .into());
        }
        Ok(())
    }

    /// Add a new frame to the thread and invoke the method. To invoke a method on an object
    /// reference, the object reference must be the first parameter in the parameters vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked.
    pub async fn execute(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
    ) -> Result<Option<Value>> {
        self.execute_with_call_site_type(class, method, parameters, None)
            .await
    }

    pub(crate) async fn execute_with_call_site_type(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
        call_site_type: Option<&Value>,
    ) -> Result<Option<Value>> {
        self.execute_inner(class, method, parameters, call_site_type, true)
            .await
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) async fn execute_from_fast_jit(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
        call_site_type: Option<&Value>,
    ) -> Result<Option<Value>> {
        // Ordinary Java calls routed through Fast-JIT slow paths are bounded by Java stack
        // capacity (`max_java_stack_size`) and `InterpreterFuture` stack growth rather than
        // reflective `MAX_NATIVE_REENTRY_DEPTH`, matching interpreted bytecode dispatch.
        self.execute_inner(class, method, parameters, call_site_type, false)
            .await
    }

    async fn execute_inner(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
        call_site_type: Option<&Value>,
        charge_native_reentry: bool,
    ) -> Result<Option<Value>> {
        crate::native_stack::InterpreterFuture::new(async {
            let mut execution = std::pin::pin!(self.execute_in_context(
                class,
                method,
                parameters,
                call_site_type,
                charge_native_reentry,
            ));
            std::future::poll_fn(|cx| {
                if let Some(context) = &self.gc_context {
                    context.with(|| execution.as_mut().poll(cx))
                } else {
                    execution.as_mut().poll(cx)
                }
            })
            .await
        })
        .await
    }

    fn enter_native_reentry(
        &self,
        class: &Class,
        method: &Method,
    ) -> Result<NativeReentryGuard<'_>> {
        let mut stack = self.stack.write();
        let limit = if stack.overflow_reserve_depth == 0 {
            MAX_NATIVE_REENTRY_DEPTH
        } else {
            MAX_NATIVE_REENTRY_DEPTH + NATIVE_REENTRY_RESERVE_DEPTH
        };
        if stack.native_reentry_depth >= limit {
            if stack.overflow_reserve_depth == 0 {
                return Err(StackOverflowError(
                    [class.name(), ".", method.name(), method.descriptor()].concat(),
                )
                .into());
            }
            return Err(InternalError(
                "StackOverflowError emergency reserve exhausted".to_string(),
            ));
        }
        stack.native_reentry_depth += 1;
        Ok(NativeReentryGuard { thread: self })
    }

    async fn execute_in_context(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
        call_site_type: Option<&Value>,
        charge_native_reentry: bool,
    ) -> Result<Option<Value>> {
        let _native_reentry = if !charge_native_reentry || crate::native_stack::in_compiled_stack()
        {
            None
        } else {
            Some(self.enter_native_reentry(class, method)?)
        };
        #[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
        if !crate::native_stack::in_compiled_stack() {
            self.check_native_stack(class, method)?;
        }
        let parameters = process_values(self, parameters).await?;
        let base_depth = self.stack.read().entries.len();
        let mut boundary = ExecutionBoundary {
            thread: self,
            depth: base_depth,
            monitor_checkpoint: self.explicit_monitors.checkpoint(),
            completed: false,
        };
        let call = MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Unresolved,
            class: class.clone(),
            method: method.clone(),
            parameters: match call_site_type {
                Some(method_type) => CallParameters::Polymorphic(parameters, method_type.clone()),
                None => parameters.into(),
            },
            has_return_type: false,
        };

        let result = match self.dispatch_method(call, None).await {
            Ok(DispatchResult::FramePushed) => self.run_interpreter(base_depth).await,
            Ok(DispatchResult::Completed(value)) => Ok(value),
            Err(error) => Err(error),
        };
        boundary.completed = !matches!(result, Err(crate::Error::Exit(_)));
        result
    }

    fn begin_scoped_access(
        vm: &VM,
        method: &Method,
        arguments: &[Value],
    ) -> Option<Arc<ScopedAccess>> {
        if !method.is_scoped_memory_access() {
            return None;
        }
        let arguments = arguments.iter().skip(usize::from(!method.is_static()));
        let sessions = method
            .parameters()
            .iter()
            .zip(arguments)
            .filter_map(|(ty, arg)| {
                let (FieldType::Object(name), Value::Object(Some(session))) = (ty, arg) else {
                    return None;
                };
                matches!(
                    name.as_str(),
                    Some(
                        "jdk/internal/misc/ScopedMemoryAccess$Scope"
                            | "jdk/internal/foreign/MemorySessionImpl"
                    )
                )
                .then(|| session.as_handle_i64())
            });
        vm.native_memory().begin_scoped_access(sessions)
    }

    pub(super) async fn dispatch_method(
        &self,
        call: MethodCall,
        caller: Option<&mut FrameState>,
    ) -> Result<DispatchResult> {
        self.dispatch_method_inner(call, caller.map(CallerFrame::State))
            .await
    }

    async fn dispatch_method_from_active(
        &self,
        call: MethodCall,
        caller: &mut ActiveFrame<'_>,
    ) -> Result<DispatchResult> {
        self.dispatch_method_inner(call, Some(CallerFrame::Active(caller)))
            .await
    }

    async fn dispatch_method_inner(
        &self,
        call: MethodCall,
        caller: Option<CallerFrame<'_, '_>>,
    ) -> Result<DispatchResult> {
        #[cfg(not(target_family = "wasm"))]
        crate::native_stack::check_entry()?;
        let scoped_access = if call.method.is_scoped_memory_access() {
            let arguments = call
                .parameters
                .as_values(caller.as_ref().map(CallerFrame::state))?;
            let vm = self.vm()?;
            Self::begin_scoped_access(&vm, &call.method, &arguments)
        } else {
            None
        };

        self.dispatch_ordinary_method(call, caller, scoped_access)
            .await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Method dispatch handles intrinsic, JIT, native, and interpreted frames uniformly"
    )]
    async fn dispatch_ordinary_method(
        &self,
        call: MethodCall,
        mut caller: Option<CallerFrame<'_, '_>>,
        scoped_access: Option<Arc<ScopedAccess>>,
    ) -> Result<DispatchResult> {
        let vm = self.vm()?;
        let MethodCall {
            intrinsic,
            class,
            method,
            parameters,
            has_return_type,
        } = call;
        let class_name = class.name();
        let method_name = method.name();
        let method_descriptor = method.descriptor();
        let method_registry = vm.method_registry();
        let mut rust_method = match intrinsic {
            crate::frame::IntrinsicBinding::Resolved(method) => method,
            crate::frame::IntrinsicBinding::Unresolved => method_registry
                .method(class_name, method_name, method_descriptor)
                .copied(),
        };
        if rust_method.is_none() && method.is_native() {
            rust_method =
                Self::resolve_prefixed_intrinsic(&vm, class_name, method_name, method_descriptor);
        }
        if rust_method.is_none() && !method.is_native() {
            self.verify_class_if_needed(&vm, &class).await?;
        }
        #[cfg(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        ))]
        let fast_jit_method = if !vm.is_debug_active()
            && !self.has_mounted_continuation()
            && rust_method.is_none()
            && self.gc_context.is_some()
        {
            if let Some(compiler) = vm.compiler() {
                compiler.compile_fast(&vm, self, &class, &method).await
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(not(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )))]
        let fast_jit_method: Option<()> = None;

        if event_enabled!(Level::DEBUG) {
            self.debug_execute(
                class_name,
                method_name,
                method_descriptor,
                &method,
                rust_method.is_some(),
                fast_jit_method.is_some(),
            );
        }

        #[cfg(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        ))]
        if let Some(fast_method) = fast_jit_method {
            let gc = vm.garbage_collector();
            let Some(thread) = self.thread.upgrade() else {
                return Err(InternalError("Call stack is not available".to_string()));
            };
            {
                let mut stack = self.stack.write();
                stack.check_capacity(Frame::stack_slots_for(&method)?, &class, &method)?;
                let frame = stack.take_frame(&self.thread, &class, &method);
                // Compiled `FastFunction`s acquire and release their own `ACC_SYNCHRONIZED`
                // monitor in prologue/epilogue so direct JIT-to-JIT and VM-dispatched entries
                // execute identical single-acquisition locking semantics.
                stack.push_jit(frame, has_return_type, MonitorGuard::default())?;
            }
            let arguments: Vec<Value> = match parameters {
                CallParameters::Stack(count) => {
                    let caller = caller.as_mut().ok_or_else(|| {
                        InternalError("Missing caller for stack arguments".to_owned())
                    })?;
                    caller.state_mut().stack.drain_values(count)?.collect()
                }
                CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => values,
            };
            #[cfg(feature = "execution-profile")]
            vm.execution_recorder.compiled(&class, &method);
            let result = {
                let _restored = caller.as_mut().and_then(CallerFrame::restore);
                crate::fast_jit::execute_fast(&fast_method, &arguments, gc, &vm, &thread).await
            };
            drop(arguments);
            self.pop_frame()?;
            Self::debug_result(&class, &method, &result);
            return result.map(DispatchResult::Completed);
        }

        // Drop `Arc<VM>` before potentially suspending on a contended monitor so blocked daemon
        // threads never pin the VM and prevent `VM::drop` / runtime teardown.
        drop(vm);
        let mut monitor_guard = if method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
        {
            let arguments = parameters.as_values(caller.as_ref().map(CallerFrame::state))?;
            let acquired = self.acquire_sync_monitor(&class, &method, &arguments).await;
            drop(arguments);
            match acquired {
                Ok(guard) => guard,
                Err(error) => {
                    if matches!(error, crate::Error::ContinuationPreempt { .. })
                        && let Some(caller_frame) = caller.as_mut()
                    {
                        match parameters {
                            CallParameters::Owned(values)
                            | CallParameters::Polymorphic(values, _) => {
                                for value in values {
                                    caller_frame.state_mut().stack.push(value)?;
                                }
                            }
                            CallParameters::Stack(_) => {}
                        }
                    }
                    return Err(error);
                }
            }
        } else {
            MonitorGuard::default()
        };

        if let Some(rust_method) = rust_method {
            let Some(thread) = self.thread.upgrade() else {
                return Err(InternalError("Call stack is not available".to_string()));
            };
            #[cfg(feature = "execution-profile")]
            self.vm()?.execution_recorder.intrinsic(&class, &method);
            let result = match rust_method {
                IntrinsicMethod::Sync(function) => {
                    let parameters =
                        parameters.into_parameters(caller.as_mut().map(CallerFrame::state_mut))?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    function(thread, parameters)
                }
                IntrinsicMethod::SyncFast { try_fast, fallback } => {
                    if let Some(fast_res) =
                        Self::try_run_fast_intrinsic(&thread, try_fast, &parameters, &mut caller)?
                    {
                        fast_res
                    } else {
                        let parameters = parameters
                            .into_parameters(caller.as_mut().map(CallerFrame::state_mut))?;
                        let _restored = caller.as_mut().and_then(CallerFrame::restore);
                        fallback(thread, parameters)
                    }
                }
                IntrinsicMethod::AsyncFast {
                    try_fast,
                    async_fallback,
                } => {
                    if let Some(fast_res) =
                        Self::try_run_fast_intrinsic(&thread, try_fast, &parameters, &mut caller)?
                    {
                        fast_res
                    } else {
                        let parameters = parameters
                            .into_parameters(caller.as_mut().map(CallerFrame::state_mut))?;
                        let _restored = caller.as_mut().and_then(CallerFrame::restore);
                        async_fallback(thread, parameters).await
                    }
                }
                IntrinsicMethod::Async(function) => {
                    let parameters =
                        parameters.into_parameters(caller.as_mut().map(CallerFrame::state_mut))?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    function(thread, parameters).await
                }
            };
            let monitor_result = monitor_guard.release();
            let result = match monitor_result {
                Ok(()) => result,
                Err(error) => Err(error),
            };
            Self::debug_result(&class, &method, &result);
            return result.map(DispatchResult::Completed);
        }

        if method.is_native() {
            #[cfg(not(target_family = "wasm"))]
            {
                let Some(thread) = self.thread.upgrade() else {
                    return Err(InternalError("Call stack is not available".to_string()));
                };
                let arguments = parameters
                    .as_values(caller.as_ref().map(CallerFrame::state))?
                    .into_owned();
                if let CallParameters::Stack(count) = parameters {
                    let caller = caller.as_mut().ok_or_else(|| {
                        InternalError("Missing caller for stack arguments".to_owned())
                    })?;
                    drop(caller.state_mut().stack.drain_values(count)?);
                }
                {
                    let mut stack = self.stack.write();
                    stack.check_capacity(Frame::stack_slots_for(&method)?, &class, &method)?;
                    let frame = stack.take_frame(&self.thread, &class, &method);
                    stack.push_native(frame, has_return_type, monitor_guard)?;
                }
                let vm = self.vm()?;
                let result = {
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    crate::jni::dispatch::invoke_jni_native_method(
                        &vm, &thread, &class, &method, &arguments,
                    )
                    .await
                };
                drop(arguments);
                let (_, monitor_result) = self.pop_frame_releasing_monitor()?;
                let result = match monitor_result {
                    Ok(()) => result,
                    Err(error) => Err(error),
                };
                Self::debug_result(&class, &method, &result);
                return result.map(DispatchResult::Completed);
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = monitor_guard.release();
                return Err(UnsatisfiedLinkError(
                    ["'", class_name, ".", method_name, method_descriptor, "'"].concat(),
                )
                .into());
            }
        }

        let vm = self.vm()?;

        let debug_active = !self.debug_exempt && vm.is_debug_active();
        let pop_frame_args = if debug_active {
            parameters
                .as_values(caller.as_ref().map(CallerFrame::state))
                .ok()
                .map(std::borrow::Cow::into_owned)
        } else {
            None
        };
        let frame_slots = Frame::stack_slots_for(&method)?;
        let deferred = {
            let mut stack = self.stack.write();
            stack.check_capacity(frame_slots, &class, &method)?;
            let mut state = stack.take_state();
            if self.gc_context.is_some() {
                let _ = state.unpin_for_sync(vm.garbage_collector());
            }
            let deferred = parameters.initialize(
                &mut state,
                &class,
                &method,
                caller.as_mut().map(CallerFrame::state_mut),
            )?;
            let frame = stack.take_frame(&self.thread, &class, &method);
            stack.push(
                frame,
                state,
                has_return_type,
                monitor_guard,
                scoped_access,
                pop_frame_args,
            )?;
            deferred
        };
        drop(deferred);
        #[cfg(feature = "execution-profile")]
        vm.execution_recorder.interpreted(&class, &method);
        if debug_active && vm.jvmti_manager().has_method_events() {
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::MethodEntry {
                    thread_id: self.id,
                    class,
                    method,
                });
        }
        Ok(DispatchResult::FramePushed)
    }

    /// Runs a zero-refcount borrowed-argument fast intrinsic directly from caller stack or owned
    /// arguments. Returns `Ok(None)` when the fast path delegates to its owning fallback, leaving
    /// `caller`'s stack untouched; otherwise consumes stack arguments and returns `Ok(Some(res))`.
    fn try_run_fast_intrinsic(
        thread: &Arc<Self>,
        try_fast: ristretto_types::FastIntrinsicMethod<Self>,
        parameters: &CallParameters,
        caller: &mut Option<CallerFrame<'_, '_>>,
    ) -> Result<Option<Result<Option<Value>>>> {
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let outcome: Result<Option<BorrowedReturn>> = match parameters {
            CallParameters::Stack(count) => {
                let caller_frame = caller.as_ref().ok_or_else(|| {
                    InternalError("Missing caller for stack arguments".to_owned())
                })?;
                caller_frame
                    .state()
                    .stack
                    .with_borrowed_last(*count, gc, |args| try_fast(thread, args))?
            }
            CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => {
                if values.len() <= 8 {
                    let mut buf = [BorrowedValue::Int(0); 8];
                    for (slot, val) in buf.iter_mut().zip(values.iter()) {
                        *slot = BorrowedValue::from_value(val);
                    }
                    let borrowed = buf.get(..values.len()).unwrap_or(&[]);
                    try_fast(thread, borrowed)
                } else {
                    let args: Vec<BorrowedValue<'_>> =
                        values.iter().map(BorrowedValue::from_value).collect();
                    try_fast(thread, &args)
                }
            }
        };
        match outcome {
            Ok(Some(ret)) => {
                if let CallParameters::Stack(count) = *parameters
                    && let Some(caller_frame) = caller.as_mut()
                {
                    caller_frame.state_mut().stack.discard(count);
                }
                Ok(Some(Ok(ret.into_opt_value(gc))))
            }
            Err(error) => {
                if let CallParameters::Stack(count) = *parameters
                    && let Some(caller_frame) = caller.as_mut()
                {
                    caller_frame.state_mut().stack.discard(count);
                }
                Ok(Some(Err(error)))
            }
            Ok(None) => Ok(None),
        }
    }

    fn active_frame(&self) -> Result<ActiveFrame<'_>> {
        let gc = self.vm().ok().map(|vm| vm.garbage_collector().clone());
        let mut stack = self.stack.write();
        let depth = stack.entries.len().saturating_sub(1);
        let entry = stack
            .entries
            .last_mut()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        let mut state = entry
            .state
            .take()
            .ok_or_else(|| InternalError("Interpreter frame state is already in use".to_owned()))?;
        if self.gc_context.is_some()
            && let Some(gc) = &gc
        {
            // Pin every live reference into GlobalRoots before releasing the stack lock so
            // GC handshakes never lose roots while `entry.state` is leased across `.await`.
            state.pin(gc);
        }
        Ok(ActiveFrame {
            thread: self,
            depth,
            frame: entry.frame.clone(),
            state,
        })
    }

    pub(super) fn pop_frame(&self) -> Result<bool> {
        let (has_return_type, _) = self.pop_frame_releasing_monitor()?;
        Ok(has_return_type)
    }

    fn pop_frame_releasing_monitor(&self) -> Result<(bool, Result<()>)> {
        let mut stack = self.stack.write();
        let StackEntry {
            frame,
            state,
            has_return_type,
            mut monitor,
            ..
        } = stack
            .pop()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        stack.recycle(frame, state);
        drop(stack);
        // Monitor release may wake another Java thread or raise IllegalMonitorStateException;
        // do it outside the stack lock.
        let monitor_result = monitor.release();
        Ok((has_return_type, monitor_result))
    }

    fn pop_frame_releasing_monitor_debug(
        &self,
        vm: &VM,
        was_popped_by_exception: bool,
        return_value: Option<Value>,
    ) -> Result<(bool, Result<()>)> {
        let mut stack = self.stack.write();
        let popped_index = stack.entries.len().saturating_sub(1);
        let StackEntry {
            frame,
            state,
            has_return_type,
            mut monitor,
            ..
        } = stack
            .pop()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        let class = frame.class().clone();
        let method = frame.method().clone();
        stack.recycle(frame, state);
        drop(stack);
        let monitor_result = monitor.release();
        let jvmti = vm.jvmti_manager();
        if !self.debug_exempt && jvmti.has_method_events() {
            jvmti.fire_event(&crate::jvmti::JvmtiEventData::MethodExit {
                thread_id: self.id,
                class: class.clone(),
                method: method.clone(),
                was_popped_by_exception,
                return_value,
            });
            if jvmti
                .try_thread_state(self.id)
                .is_some_and(|ts| ts.take_frame_pop(popped_index))
            {
                jvmti.fire_event(&crate::jvmti::JvmtiEventData::FramePop {
                    thread_id: self.id,
                    class,
                    method,
                    was_popped_by_exception,
                });
            }
        }
        Ok((has_return_type, monitor_result))
    }

    /// Execute ordinary calls and returns within one bounded synchronous stack borrow.
    /// No intrinsic or asynchronous handler runs under this lock. Stack walkers can observe
    /// the complete frame chain and exact bytecode PCs at every batch boundary.
    #[expect(
        clippy::too_many_lines,
        reason = "Synchronous interpreter loop handles inline calls, zero-refcount returns, and safepoint exits"
    )]
    pub(super) fn run_sync_interpreter(
        &self,
        vm: &VM,
        base_depth: usize,
    ) -> Result<InterpreterExit> {
        let debug = event_enabled!(Level::DEBUG);
        let debug_active = !self.debug_exempt && vm.is_debug_active();
        let in_continuation = self.has_mounted_continuation();
        let mut stack = self.stack.write();
        let mut remaining = if debug_active {
            1
        } else {
            INSTRUCTION_BATCH_SIZE
        };
        let mut budget = self.instruction_budget();
        while remaining != 0 {
            let boundary = if !debug && !debug_active {
                let reg_outcome = if in_continuation {
                    crate::reg_vm::execute_reg_batch::<true>(
                        self,
                        vm,
                        &mut stack,
                        &mut budget,
                        true,
                    )?
                } else {
                    crate::reg_vm::execute_reg_batch::<false>(
                        self,
                        vm,
                        &mut stack,
                        &mut budget,
                        false,
                    )?
                };
                match reg_outcome {
                    crate::reg_vm::RegBatchOutcome::RootReturn(Some(fv)) => {
                        BatchExit::ReturnFrame(fv)
                    }
                    crate::reg_vm::RegBatchOutcome::RootReturn(None) => {
                        BatchExit::Complete(ExecutionResult::Return(None))
                    }
                    crate::reg_vm::RegBatchOutcome::Exit(exit) => exit,
                    #[cfg(all(
                        not(target_family = "wasm"),
                        target_endian = "little",
                        target_pointer_width = "64",
                        not(any(
                            target_arch = "mips",
                            target_arch = "mips64",
                            target_os = "dragonfly",
                            target_os = "solaris"
                        ))
                    ))]
                    crate::reg_vm::RegBatchOutcome::Osr { osr_bci } => {
                        return Ok(InterpreterExit::Osr { osr_bci });
                    }
                    crate::reg_vm::RegBatchOutcome::UseStackInterpreter => {
                        let entry = stack.entries.last_mut().ok_or_else(|| {
                            InternalError("Interpreter stack unexpectedly empty".to_owned())
                        })?;
                        let state = entry.state.as_mut().ok_or_else(|| {
                            InternalError("Interpreter frame state is already in use".to_owned())
                        })?;
                        entry.frame.execute_sync_batch_with_budget(
                            &mut budget,
                            state,
                            &mut remaining,
                            false,
                        )?
                    }
                }
            } else {
                let entry = stack.entries.last_mut().ok_or_else(|| {
                    InternalError("Interpreter stack unexpectedly empty".to_owned())
                })?;
                let state = entry.state.as_mut().ok_or_else(|| {
                    InternalError("Interpreter frame state is already in use".to_owned())
                })?;
                entry.frame.execute_sync_batch_with_budget(
                    &mut budget,
                    state,
                    &mut remaining,
                    debug,
                )?
            };
            let entry_monitor_held = stack
                .entries
                .last()
                .is_some_and(|entry| entry.monitor.is_held());
            match boundary {
                BatchExit::Complete(ExecutionResult::Call(call)) => {
                    if debug
                        || debug_active
                        || !stack.can_push_interpreted_in(vm, &call, in_continuation)
                    {
                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                            ExecutionResult::Call(call),
                        )));
                    }
                    match stack.push_interpreted(self, vm, call) {
                        Ok(deferred) => {
                            if deferred.is_some() {
                                // Drop owned values outside stack lock.
                                drop(stack);
                                drop(deferred);
                                return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                                    ExecutionResult::Continue,
                                )));
                            }
                        }
                        Err(error) => {
                            return Ok(InterpreterExit::Boundary(BatchExit::Fault(error)));
                        }
                    }
                }
                BatchExit::ReturnFrame(ret_val) => {
                    if debug || debug_active || entry_monitor_held {
                        let rooted = ret_val.into_value(Some(vm.garbage_collector()), None);
                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                            ExecutionResult::Return(Some(rooted)),
                        )));
                    }
                    let entry = stack.pop().ok_or_else(|| {
                        InternalError("Interpreter stack unexpectedly empty".to_owned())
                    })?;
                    let has_return_type = entry.has_return_type;
                    if stack.entries.len() == base_depth {
                        let rooted = ret_val.into_value(Some(vm.garbage_collector()), None);
                        stack.recycle(entry.frame, entry.state);
                        return Ok(InterpreterExit::Completed(Some(rooted)));
                    }
                    stack.recycle(entry.frame, entry.state);
                    let caller = stack.entries.last_mut().ok_or_else(|| {
                        InternalError("Interpreter caller unexpectedly missing".to_owned())
                    })?;
                    let state = caller.state.as_mut().ok_or_else(|| {
                        InternalError("Interpreter caller state is already in use".to_owned())
                    })?;
                    if let Err(error) =
                        caller
                            .frame
                            .complete_call_frame(state, ret_val, has_return_type)
                    {
                        return Ok(InterpreterExit::Boundary(BatchExit::Fault(error)));
                    }
                }
                BatchExit::Complete(ExecutionResult::Return(value)) => {
                    // Release monitors and log results outside the stack lock.
                    if debug || debug_active || entry_monitor_held {
                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                            ExecutionResult::Return(value),
                        )));
                    }
                    let entry = stack.pop().ok_or_else(|| {
                        InternalError("Interpreter stack unexpectedly empty".to_owned())
                    })?;
                    let has_return_type = entry.has_return_type;
                    stack.recycle(entry.frame, entry.state);
                    if stack.entries.len() == base_depth {
                        return Ok(InterpreterExit::Completed(value));
                    }
                    let caller = stack.entries.last_mut().ok_or_else(|| {
                        InternalError("Interpreter caller unexpectedly missing".to_owned())
                    })?;
                    let state = caller.state.as_mut().ok_or_else(|| {
                        InternalError("Interpreter caller state is already in use".to_owned())
                    })?;
                    if let Err(error) = caller.frame.complete_call(state, value, has_return_type) {
                        return Ok(InterpreterExit::Boundary(BatchExit::Fault(error)));
                    }
                }
                boundary => return Ok(InterpreterExit::Boundary(boundary)),
            }
            if self.has_thread_control_event()
                || self
                    .gc_context
                    .as_ref()
                    .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
            {
                break;
            }
        }
        Ok(InterpreterExit::Boundary(BatchExit::Complete(
            ExecutionResult::Continue,
        )))
    }

    async fn service_safepoints(&self, base_depth: usize) -> Result<bool> {
        if let Ok(vm) = self.vm()
            && let Ok(exit_state) = ristretto_types::VmExitState::for_vm(&*vm)
            && let Some(code) = exit_state.exit_code()
            && exit_state.is_shutting_down_for(self.id)
        {
            return Err(crate::Error::Exit(code));
        }
        // Service any pending zero-STW GC handshake immediately after releasing `self.stack`.
        if let Some(context) = &self.gc_context {
            context.poll_safepoint_if_needed();
        }
        if self.has_thread_control_event()
            && let Err(error) = self.poll_thread_control().await
        {
            Box::pin(self.propagate_error(base_depth, error, false)).await?;
            return Ok(true);
        }
        Ok(false)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Interpreter loop integrates debug breakpoints, single-step, suspension, and exception propagation"
    )]
    pub(super) async fn run_interpreter(&self, base_depth: usize) -> Result<Option<Value>> {
        loop {
            if self.service_safepoints(base_depth).await? {
                continue;
            }
            // Keep `Arc<VM>` tightly scoped so suspended daemon threads never hold a strong VM
            // reference across `.await` points (which would prevent VM shutdown and `LocalSet`
            // teardown).
            let debug_active = !self.debug_exempt && self.vm()?.is_debug_active();
            if debug_active {
                match self.debug_before_instruction(base_depth).await? {
                    DebugStepOutcome::Continue => {}
                    DebugStepOutcome::ForceEarlyReturn(value) => {
                        let (has_return_type, monitor_result) = if let Ok(vm) = self.vm() {
                            self.pop_frame_releasing_monitor_debug(&vm, false, value.clone())?
                        } else {
                            self.pop_frame_releasing_monitor()?
                        };
                        if let Err(error) = monitor_result {
                            Box::pin(self.propagate_error(base_depth, error, false)).await?;
                            continue;
                        }
                        if self.stack.read().entries.len() == base_depth {
                            return Ok(value);
                        }
                        let mut caller = self.active_frame()?;
                        let result =
                            caller
                                .frame
                                .complete_call(&mut caller.state, value, has_return_type);
                        drop(caller);
                        if let Err(error) = result {
                            Box::pin(self.propagate_error(base_depth, error, false)).await?;
                        }
                        continue;
                    }
                    DebugStepOutcome::PopFrames(count) => {
                        self.debug_pop_frames_for_reinvoke(base_depth, count)?;
                        continue;
                    }
                    DebugStepOutcome::Throw(throwable) => {
                        Box::pin(self.propagate_error(
                            base_depth,
                            crate::Error::Throwable(throwable),
                            false,
                        ))
                        .await?;
                        continue;
                    }
                }
            }
            let batch = {
                let vm = self.vm()?;
                self.run_sync_interpreter(&vm, base_depth)
            };
            if self.service_safepoints(base_depth).await? {
                continue;
            }
            let boundary = match batch {
                Ok(InterpreterExit::Completed(value)) => return Ok(value),
                Ok(InterpreterExit::Boundary(BatchExit::Complete(ExecutionResult::Continue))) => {
                    continue;
                }
                #[cfg(all(
                    not(target_family = "wasm"),
                    target_endian = "little",
                    target_pointer_width = "64",
                    not(any(
                        target_arch = "mips",
                        target_arch = "mips64",
                        target_os = "dragonfly",
                        target_os = "solaris"
                    ))
                ))]
                Ok(InterpreterExit::Osr { osr_bci }) => {
                    if let Some(osr_outcome) = self.try_execute_osr(osr_bci).await {
                        match osr_outcome {
                            Ok(value) => {
                                let (has_return_type, monitor_result) =
                                    self.pop_frame_releasing_monitor()?;
                                if let Err(error) = monitor_result {
                                    Box::pin(self.propagate_error(base_depth, error, false))
                                        .await?;
                                    continue;
                                }
                                if self.stack.read().entries.len() == base_depth {
                                    return Ok(value);
                                }
                                let mut caller = self.active_frame()?;
                                let result = caller.frame.complete_call(
                                    &mut caller.state,
                                    value,
                                    has_return_type,
                                );
                                drop(caller);
                                if let Err(error) = result {
                                    Box::pin(self.propagate_error(base_depth, error, false))
                                        .await?;
                                }
                            }
                            Err(error) => {
                                Box::pin(self.propagate_error(base_depth, error, true)).await?;
                            }
                        }
                    }
                    continue;
                }
                Ok(InterpreterExit::Boundary(boundary)) => boundary,
                Err(error) => {
                    Box::pin(self.propagate_error(base_depth, error, true)).await?;
                    continue;
                }
            };
            let mut active = self.active_frame()?;
            let result = match active.frame.resume_batch(&mut active.state, boundary).await {
                Ok(ExecutionResult::Continue) => Ok(None),
                Ok(ExecutionResult::Call(call)) => {
                    let has_return_type = call.has_return_type;
                    match self.dispatch_method_from_active(call, &mut active).await {
                        Ok(DispatchResult::FramePushed) => Ok(None),
                        Ok(DispatchResult::Completed(value)) => active
                            .frame
                            .complete_call(&mut active.state, value, has_return_type)
                            .map(|()| None)
                            .map_err(|error| (error, false)),
                        Err(error) => Err((error, false)),
                    }
                }
                Ok(ExecutionResult::Return(value)) => Ok(Some(value)),
                Ok(ExecutionResult::ContinueAtInstruction(_)) => {
                    return Err(InternalError(
                        "Frame returned an unprocessed branch result".to_owned(),
                    ));
                }
                Err(error) => Err((error, true)),
            };
            if let Err((crate::Error::ContinuationYield, _)) = &result {
                active
                    .frame
                    .complete_call(&mut active.state, Some(Value::Int(0)), true)?;
                drop(active);
                self.freeze_innermost_continuation().await?;
                return Err(crate::Error::ContinuationYield);
            }
            if let Err((crate::Error::ContinuationPreempt { advance_void_call }, _)) = &result {
                let advance_void_call = *advance_void_call;
                if advance_void_call {
                    active.frame.complete_call(&mut active.state, None, false)?;
                }
                drop(active);
                self.freeze_innermost_continuation().await?;
                return Err(crate::Error::ContinuationPreempt { advance_void_call });
            }
            if let Ok(Some(value)) = &result {
                Self::debug_result(
                    active.frame.class(),
                    active.frame.method(),
                    &Ok(value.clone()),
                );
            }
            if let Err((error, true)) = &result {
                Self::debug_error(active.frame.class(), active.frame.method(), error);
            }
            drop(active);
            match result {
                Ok(None) => {}
                Ok(Some(value)) => {
                    let (has_return_type, monitor_result) =
                        if debug_active && let Ok(vm) = self.vm() {
                            self.pop_frame_releasing_monitor_debug(&vm, false, value.clone())?
                        } else {
                            self.pop_frame_releasing_monitor()?
                        };
                    if let Err(error) = monitor_result {
                        Box::pin(self.propagate_error(base_depth, error, false)).await?;
                        continue;
                    }
                    if self.stack.read().entries.len() == base_depth {
                        return Ok(value);
                    }
                    let mut caller = self.active_frame()?;
                    let result =
                        caller
                            .frame
                            .complete_call(&mut caller.state, value, has_return_type);
                    drop(caller);
                    if let Err(error) = result {
                        Box::pin(self.propagate_error(base_depth, error, false)).await?;
                    }
                }
                Err((error, skip_current)) => {
                    Box::pin(self.propagate_error(base_depth, error, skip_current)).await?;
                }
            }
        }
    }

    /// Reconstructs outer→inner Java frames from a Tier-2 fast-JIT deoptimization trap and
    /// executes them to completion in the Stage-3 Register VM.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) async fn execute_deopt_frames(
        &self,
        frames: Vec<DeoptFrameInput>,
        hide_top_jit_entry: bool,
    ) -> Result<Option<Value>> {
        use crate::local_variables::FrameValue;

        struct RestoreHiddenJitGuard<'a> {
            thread: &'a Thread,
            entry: Option<StackEntry>,
        }
        impl Drop for RestoreHiddenJitGuard<'_> {
            fn drop(&mut self) {
                if let Some(entry) = self.entry.take() {
                    let mut stack = self.thread.stack.write();
                    stack.used_slots = stack.used_slots.saturating_add(entry.slots);
                    stack.entries.push(entry);
                }
            }
        }

        let gc = self.vm()?.garbage_collector().clone();
        let monitor_checkpoint = self.explicit_monitors.checkpoint();
        let (hidden_entry, base_depth) = {
            let mut stack = self.stack.write();
            let hidden = if hide_top_jit_entry
                && stack
                    .entries
                    .last()
                    .is_some_and(|e| e.is_jit && e.state.is_none())
            {
                stack.pop()
            } else {
                None
            };
            let base = stack.entries.len();
            (hidden, base)
        };
        let _restore_hidden = RestoreHiddenJitGuard {
            thread: self,
            entry: hidden_entry,
        };
        let mut boundary = ExecutionBoundary {
            thread: self,
            depth: base_depth,
            monitor_checkpoint,
            completed: false,
        };
        {
            let mut stack = self.stack.write();
            for input in &frames {
                let mut state = stack.take_state();
                if self.gc_context.is_some() {
                    let _ = state.unpin_for_sync(&gc);
                }
                let max_locals = input.method.max_locals();
                let mut frame_locals = vec![FrameValue::Unused; max_locals];
                for (slot, val) in &input.locals {
                    if let Some(dst) = frame_locals.get_mut(usize::from(*slot)) {
                        *dst = FrameValue::from_value(val);
                    }
                }
                state.locals.overwrite_from_frame_slice(&frame_locals);
                state.stack.reset(input.method.max_stack());
                let frame_stack: Vec<FrameValue> =
                    input.stack.iter().map(FrameValue::from_value).collect();
                state.stack.overwrite_from_frame_slice(&frame_stack);
                let frame = stack.take_frame(&self.thread, &input.class, &input.method);
                frame.set_program_counter(input.bci);
                stack.push(
                    frame,
                    state,
                    input.has_return_type,
                    MonitorGuard::default(),
                    None,
                    None,
                )?;
            }
        }
        // Drop rooted `Value` inputs strictly after `FrameRootScanner` can see the pushed frames.
        drop(frames);
        let result = Box::pin(self.run_interpreter(base_depth)).await;
        if result.is_ok() {
            boundary.completed = true;
        }
        result
    }

    /// Attempts Hot-Loop On-Stack Replacement (OSR) for the current top Register-VM frame at empty-
    /// stack loop header `osr_bci`. Returns `None` if OSR is unavailable/unsupported so the
    /// Register VM continues seamlessly.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[expect(
        clippy::cast_sign_loss,
        reason = "raw 64-bit OSR local cells preserve exact JVM bit patterns"
    )]
    async fn try_execute_osr(&self, osr_bci: usize) -> Option<Result<Option<Value>>> {
        use crate::local_variables::FrameValue;
        use ristretto_jit::fast::FastValueKind;

        let vm = self.vm().ok()?;
        if vm.is_debug_active() || self.has_mounted_continuation() || self.gc_context.is_none() {
            return None;
        }
        let compiler = vm.compiler()?;
        if compiler.is_interpreted() {
            return None;
        }
        let thread_arc = self.thread.upgrade()?;
        let gc = vm.garbage_collector().clone();

        let (class, method, raw_locals, local_kinds, rooted_refs) = {
            let stack = self.stack.read();
            let entry = stack.entries.last()?;
            let state = entry.state.as_ref()?;
            if !state.stack.as_frame_slice().is_empty() || entry.monitor.is_held() {
                return None;
            }
            let slice = state.locals.as_frame_slice();
            let mut raw = Vec::with_capacity(slice.len());
            let mut kinds = Vec::with_capacity(slice.len());
            let mut roots = Vec::new();
            for &fv in slice {
                match fv {
                    FrameValue::Unused => {
                        raw.push(0);
                        kinds.push(FastValueKind::Void);
                    }
                    FrameValue::Int(v) => {
                        raw.push(i64::from(v) as u64);
                        kinds.push(FastValueKind::Int);
                    }
                    FrameValue::Long(v) => {
                        raw.push(v as u64);
                        kinds.push(FastValueKind::Long);
                    }
                    FrameValue::Float(v) => {
                        raw.push(u64::from(v.to_bits()));
                        kinds.push(FastValueKind::Float);
                    }
                    FrameValue::Double(v) => {
                        raw.push(v.to_bits());
                        kinds.push(FastValueKind::Double);
                    }
                    FrameValue::Object(href) => {
                        if href.is_null() {
                            raw.push(0);
                        } else {
                            let obj =
                                ristretto_classloader::GcObject::from_heap_ref_rooted(&gc, href)?;
                            raw.push(obj.header_ptr() as usize as u64);
                            roots.push(obj);
                        }
                        kinds.push(FastValueKind::Object);
                    }
                }
            }
            (
                entry.frame.class().clone(),
                entry.frame.method().clone(),
                raw,
                kinds,
                roots,
            )
        };

        let osr_fn = compiler
            .compile_osr(&vm, self, &class, &method, osr_bci, &local_kinds)
            .await?;

        // Transition the top frame into a standard `is_jit` frame (releasing stale pre-OSR locals)
        // now that `rooted_refs` roots all live OSR entry objects and `FastShadowFrame` takes over.
        {
            let mut stack = self.stack.write();
            let recycled = if let Some(entry) = stack.entries.last_mut() {
                entry.is_jit = true;
                entry.state.take().map(|state| (entry.frame.clone(), state))
            } else {
                None
            };
            if let Some((frame, state)) = recycled {
                stack.recycle(frame, Some(state));
            }
        }

        let result = crate::fast_jit::execute_fast_osr(
            &osr_fn,
            &raw_locals,
            &rooted_refs,
            &gc,
            &vm,
            &thread_arc,
        )
        .await;
        Some(result)
    }

    pub(super) async fn propagate_error(
        &self,
        base_depth: usize,
        mut error: crate::Error,
        skip_current: bool,
    ) -> Result<()> {
        let debug_active = !self.debug_exempt && self.vm().is_ok_and(|vm| vm.is_debug_active());
        if debug_active {
            self.service_debug_suspend_simple().await?;
        }
        if skip_current {
            let (_, monitor_result) = if debug_active && let Ok(vm) = self.vm() {
                self.pop_frame_releasing_monitor_debug(&vm, true, None)?
            } else {
                self.pop_frame_releasing_monitor()?
            };
            if let Err(monitor_error) = monitor_result {
                error = monitor_error;
            }
        }
        loop {
            if self.stack.read().entries.len() == base_depth {
                return Err(error);
            }
            let mut active = self.active_frame()?;
            let result = active.frame.handle_error(&mut active.state, error).await;
            if let Err(error) = &result {
                Self::debug_error(active.frame.class(), active.frame.method(), error);
            }
            drop(active);
            match result {
                Ok(()) => {
                    if debug_active {
                        self.service_debug_suspend_simple().await?;
                    }
                    return Ok(());
                }
                Err(next_error) => {
                    let (_, monitor_result) = if debug_active && let Ok(vm) = self.vm() {
                        self.pop_frame_releasing_monitor_debug(&vm, true, None)?
                    } else {
                        self.pop_frame_releasing_monitor()?
                    };
                    error = match monitor_result {
                        Ok(()) => next_error,
                        Err(monitor_error) => monitor_error,
                    };
                }
            }
        }
    }

    fn debug_result(class: &Arc<Class>, method: &Arc<Method>, result: &Result<Option<Value>>) {
        if !event_enabled!(Level::DEBUG) {
            return;
        }
        let result_str = match result {
            Ok(Some(value)) => {
                let mut value = value.to_string();
                if value.len() > 100 {
                    value.truncate(value.floor_char_boundary(97));
                    value.push_str("...");
                }
                value
            }
            Ok(None) => "void".to_string(),
            Err(error) => format!("[ERROR] {error}"),
        };
        debug!(
            "result: {}.{}{}: {result_str}",
            class.name(),
            method.name(),
            method.descriptor()
        );
    }

    fn debug_error(class: &Arc<Class>, method: &Arc<Method>, error: &crate::Error) {
        if event_enabled!(Level::DEBUG) {
            debug!(
                "result: {}.{}{}: [ERROR] {error}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
    }

    /// Debug the execution of a method.
    #[expect(clippy::unused_self)]
    fn debug_execute(
        &self,
        class_name: &str,
        method_name: &str,
        method_descriptor: &str,
        method: &Arc<Method>,
        is_rust: bool,
        is_jit: bool,
    ) {
        let execution_type = if is_rust {
            "rust"
        } else if is_jit {
            "jit"
        } else {
            "int"
        };
        let access_flags = method.access_flags();
        debug!(
            "execute({execution_type}): {class_name}.{method_name}{method_descriptor} {access_flags}"
        );
    }

    /// Add a new frame to the thread and invoke the method. To invoke a method on an object
    /// reference, the object reference must be the first parameter in the parameters vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked.
    pub async fn try_execute(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
    ) -> Result<Value> {
        let result = Box::pin(self.execute(class, method, parameters)).await?;
        match result {
            Some(value) => Ok(value),
            None => Err(InternalError("No return value".to_string())),
        }
    }

    /// Create a new VM Object by invoking the constructor of the specified class.
    ///
    /// # Errors
    ///
    /// if the object cannot be created
    pub async fn object<C, M>(
        &self,
        class_name: C,
        descriptor: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Send + Sync,
        M: AsRef<str> + Send + Sync,
    {
        let class_name = class_name.as_ref();
        let descriptor = &["(", descriptor.as_ref(), ")V"].concat();
        let class = self.class(class_name).await?;
        let Some(constructor) = class.method(CONSTRUCTOR_NAME, descriptor) else {
            return Err(InternalError(
                ["No constructor found: ", class_name, ".<init>", descriptor].concat(),
            ));
        };

        let parameters = process_values(self, parameters).await?;
        let mut constructor_parameters = Vec::with_capacity(parameters.len() + 1);
        let gc = self.vm()?.garbage_collector().clone();
        let instance = Object::new_in_async(&gc, class.clone()).await?;
        let object = Value::try_from_object_async(&gc, instance).await?;
        drop(gc);
        constructor_parameters.push(object.clone());
        constructor_parameters.extend(parameters);
        Box::pin(self.execute(&class, &constructor, &constructor_parameters)).await?;
        Ok(object)
    }
}
