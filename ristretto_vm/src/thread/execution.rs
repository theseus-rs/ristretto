#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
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
use crate::frame::fast_dispatch::{FastDispatchConfig, FastSyncLoopExit};
use crate::frame::{
    BatchExit, CallParameters, ExecutionResult, FrameState, INSTRUCTION_BATCH_SIZE, MethodCall,
};
use crate::intrinsic_methods::{BoundIntrinsic, validate_custom_return};
use crate::java_object::JavaObject;
use crate::local_variables::FrameValue;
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

/// Caller frame state passed to method dispatch, either leased from `Thread.stack` (`Active`),
/// kept directly inside `Thread.stack` (`InStack`), or standalone (`State`, used by unit tests).
enum CallerFrame<'a, 'b> {
    Active(&'a mut ActiveFrame<'b>),
    InStack(&'b Thread),
    State(&'a mut FrameState),
}

impl<'b> CallerFrame<'_, 'b> {
    fn as_values<'a>(
        caller: Option<&'a Self>,
        parameters: &'a CallParameters,
    ) -> Result<std::borrow::Cow<'a, [Value]>> {
        match caller {
            Some(Self::Active(active)) => parameters.as_values(Some(&active.state)),
            Some(Self::State(state)) => parameters.as_values(Some(state)),
            Some(Self::InStack(thread)) => match parameters {
                CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => {
                    Ok(std::borrow::Cow::Borrowed(values))
                }
                CallParameters::Stack(count) => {
                    let stack = thread.stack.read();
                    let top = stack
                        .top_entry()
                        .and_then(|entry| entry.state.as_ref())
                        .ok_or_else(|| {
                            InternalError("Missing caller for stack arguments".to_owned())
                        })?;
                    Ok(std::borrow::Cow::Owned(top.stack.last_values(*count)?))
                }
            },
            None => parameters.as_values(None),
        }
    }

    fn drain_values_vec(
        caller: &mut Option<Self>,
        parameters: CallParameters,
    ) -> Result<Vec<Value>> {
        match parameters {
            CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => Ok(values),
            CallParameters::Stack(count) => match caller.as_mut() {
                Some(Self::Active(active)) => Ok(active.state.stack.drain_values(count)?.collect()),
                Some(Self::State(state)) => Ok(state.stack.drain_values(count)?.collect()),
                Some(Self::InStack(thread)) => {
                    let mut stack = thread.stack.write();
                    let top = stack
                        .entries
                        .last_mut()
                        .and_then(|entry| entry.state.as_mut())
                        .ok_or_else(|| {
                            InternalError("Missing caller for stack arguments".to_owned())
                        })?;
                    Ok(top.stack.drain_values(count)?.collect())
                }
                None => Err(InternalError(
                    "Missing caller for stack arguments".to_owned(),
                )),
            },
        }
    }

    fn into_parameters(
        caller: &mut Option<Self>,
        parameters: CallParameters,
    ) -> Result<crate::Parameters> {
        match parameters {
            CallParameters::Owned(values) => Ok(crate::Parameters::new(values)),
            CallParameters::Polymorphic(values, site) => {
                let mut params = crate::Parameters::new(values);
                match site {
                    crate::frame::PolymorphicSite::MethodType(method_type) => {
                        params.set_call_site_type(method_type);
                    }
                    crate::frame::PolymorphicSite::Signature(signature) => {
                        params.set_call_site_signature(signature);
                    }
                }
                Ok(params)
            }
            CallParameters::Stack(count) => Ok(crate::Parameters::new(Self::drain_values_vec(
                caller,
                CallParameters::Stack(count),
            )?)),
        }
    }

    fn push_back_values(&mut self, values: Vec<Value>) -> Result<()> {
        match self {
            Self::Active(active) => {
                for value in values {
                    active.state.stack.push(value)?;
                }
            }
            Self::State(state) => {
                for value in values {
                    state.stack.push(value)?;
                }
            }
            Self::InStack(thread) => {
                let mut stack = thread.stack.write();
                if let Some(state) = stack.entries.last_mut().and_then(|e| e.state.as_mut()) {
                    for value in values {
                        state.stack.push(value)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn with_borrowed_stack<R>(
        &self,
        count: usize,
        gc: &Arc<ristretto_gc::GarbageCollector>,
        f: impl FnOnce(&[BorrowedValue<'_>]) -> R,
    ) -> Result<R> {
        match self {
            Self::Active(active) => active.state.stack.with_borrowed_last(count, gc, f),
            Self::State(state) => state.stack.with_borrowed_last(count, gc, f),
            Self::InStack(thread) => {
                let stack = thread.stack.read();
                let top = stack
                    .top_entry()
                    .and_then(|entry| entry.state.as_ref())
                    .ok_or_else(|| {
                        InternalError("Missing caller for stack arguments".to_owned())
                    })?;
                top.stack.with_borrowed_last(count, gc, f)
            }
        }
    }

    fn discard_stack(&mut self, count: usize) {
        match self {
            Self::Active(active) => active.state.stack.discard(count),
            Self::State(state) => state.stack.discard(count),
            Self::InStack(thread) => {
                let mut stack = thread.stack.write();
                if let Some(state) = stack.entries.last_mut().and_then(|e| e.state.as_mut()) {
                    state.stack.discard(count);
                }
            }
        }
    }

    fn restore(&mut self) -> Option<RestoredActiveFrameGuard<'_, 'b>> {
        match self {
            Self::Active(active) => Some(RestoredActiveFrameGuard::enter(active)),
            Self::InStack(_) | Self::State(_) => None,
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
        let initial_revoked = owner.inflate_monitor_async_with_revocation().await;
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
        if initial_revoked {
            monitor.disable_deflation();
        }
        let logical_id = self.logical_thread_id();
        loop {
            if owner.inflate_monitor_async_with_revocation().await {
                monitor.disable_deflation();
            }
            if !monitor.try_acquire(logical_id)? && !self.try_preempt_for_monitor(&monitor).await? {
                self.acquire_sync_monitor_blocked(
                    &monitor,
                    id,
                    Value::Object(Some(owner.rooted_clone())),
                    logical_id,
                    track_time,
                )
                .await?;
            }
            let (inflated, revoked) = owner.try_inflate_monitor_sync_with_revocation();
            if revoked {
                monitor.disable_deflation();
            }
            if inflated {
                break;
            }
            let _ = monitor.release(logical_id);
        }
        Ok(MonitorGuard::held(
            id,
            monitor,
            logical_id,
            Value::Object(Some(owner)),
        ))
    }

    /// Blocks waiting to acquire `monitor` while reporting `BLOCKED` thread status and contention
    /// metrics.
    async fn acquire_sync_monitor_blocked(
        &self,
        monitor: &ristretto_types::monitor::Monitor,
        id: i64,
        owner: Value,
        logical_id: u64,
        track_time: bool,
    ) -> Result<()> {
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
        self.metrics.set_waiting_monitor(id, owner, true);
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
        Ok(())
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
        let site = call_site_type
            .cloned()
            .map(crate::frame::PolymorphicSite::MethodType);
        self.execute_inner(class, method, parameters, site, true)
            .await
    }

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) async fn execute_from_fast_jit(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: Vec<Value>,
        call_site: Option<crate::frame::PolymorphicSite>,
    ) -> Result<Option<Value>> {
        // Ordinary Java calls routed through Fast-JIT slow paths are bounded by Java stack
        // capacity (`max_java_stack_size`) and `InterpreterFuture` stack growth rather than
        // reflective `MAX_NATIVE_REENTRY_DEPTH`, matching interpreted bytecode dispatch.
        // Passing owned `Vec<Value>` directly avoids redundant `process_values` cloning + GC root
        // registration on every slow-path call.
        crate::native_stack::InterpreterFuture::new(async {
            let mut execution = std::pin::pin!(
                self.execute_values_in_context(class, method, parameters, call_site, false,)
            );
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

    async fn execute_inner(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: &[impl RustValue],
        call_site: Option<crate::frame::PolymorphicSite>,
        charge_native_reentry: bool,
    ) -> Result<Option<Value>> {
        crate::native_stack::InterpreterFuture::new(async {
            let mut execution = std::pin::pin!(self.execute_in_context(
                class,
                method,
                parameters,
                call_site,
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
        call_site: Option<crate::frame::PolymorphicSite>,
        charge_native_reentry: bool,
    ) -> Result<Option<Value>> {
        let parameters = process_values(self, parameters).await?;
        self.execute_values_in_context(class, method, parameters, call_site, charge_native_reentry)
            .await
    }

    async fn execute_values_in_context(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        parameters: Vec<Value>,
        call_site: Option<crate::frame::PolymorphicSite>,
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
            parameters: match call_site {
                Some(site) => CallParameters::Polymorphic(parameters, site),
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

    async fn dispatch_method_from_stack(&self, call: MethodCall) -> Result<DispatchResult> {
        self.dispatch_method_inner(call, Some(CallerFrame::InStack(self)))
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
            let arguments = CallerFrame::as_values(caller.as_ref(), &call.parameters)?;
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
            crate::frame::IntrinsicBinding::Unresolved => {
                method_registry.bind(class_name, &method)?
            }
        };
        if rust_method.is_none() && method.is_native() {
            rust_method =
                Self::resolve_prefixed_intrinsic(&vm, class_name, method_name, method_descriptor);
        }
        if rust_method.is_none() && !method.is_native() {
            self.verify_class_if_needed(&vm, &class).await?;
        }
        #[cfg(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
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
        #[cfg(not(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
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

        #[cfg(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        ))]
        if let Some(fast_method) = fast_jit_method {
            let gc = vm.garbage_collector();
            let Some(thread) = self.thread.upgrade() else {
                return Err(InternalError("Call stack is not available".to_string()));
            };
            let arguments = {
                let mut stack = self.stack.write();
                stack.check_capacity(Frame::stack_slots_for(&method)?, &class, &method)?;
                let arguments = match parameters {
                    CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => {
                        values
                    }
                    CallParameters::Stack(count) => match caller.as_mut() {
                        Some(CallerFrame::Active(active)) => {
                            active.state.stack.drain_values(count)?.collect()
                        }
                        Some(CallerFrame::State(state)) => {
                            state.stack.drain_values(count)?.collect()
                        }
                        Some(CallerFrame::InStack(_)) => stack
                            .entries
                            .last_mut()
                            .and_then(|e| e.state.as_mut())
                            .ok_or_else(|| {
                                InternalError("Missing caller for stack arguments".to_owned())
                            })?
                            .stack
                            .drain_values(count)?
                            .collect(),
                        None => {
                            return Err(InternalError(
                                "Missing caller for stack arguments".to_owned(),
                            ));
                        }
                    },
                };
                let frame = stack.take_frame(&self.thread, &class, &method);
                // Compiled `FastFunction`s acquire and release their own `ACC_SYNCHRONIZED`
                // monitor in prologue/epilogue so direct JIT-to-JIT and VM-dispatched entries
                // execute identical single-acquisition locking semantics.
                stack.push_jit(frame, has_return_type, MonitorGuard::default())?;
                arguments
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
            let arguments = CallerFrame::as_values(caller.as_ref(), &parameters)?;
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
                                caller_frame.push_back_values(values)?;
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
                BoundIntrinsic::Builtin(IntrinsicMethod::Sync(function)) => {
                    let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    function(thread, parameters)
                }
                BoundIntrinsic::Builtin(IntrinsicMethod::SyncFast { try_fast, fallback }) => {
                    if let Some(fast_res) =
                        Self::try_run_fast_intrinsic(&thread, try_fast, &parameters, &mut caller)?
                    {
                        fast_res
                    } else {
                        let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                        let _restored = caller.as_mut().and_then(CallerFrame::restore);
                        fallback(thread, parameters)
                    }
                }
                BoundIntrinsic::Builtin(IntrinsicMethod::AsyncFast {
                    try_fast,
                    async_fallback,
                }) => {
                    if let Some(fast_res) =
                        Self::try_run_fast_intrinsic(&thread, try_fast, &parameters, &mut caller)?
                    {
                        fast_res
                    } else {
                        let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                        let _restored = caller.as_mut().and_then(CallerFrame::restore);
                        async_fallback(thread, parameters).await
                    }
                }
                BoundIntrinsic::Builtin(IntrinsicMethod::Async(function)) => {
                    let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    function(thread, parameters).await
                }
                BoundIntrinsic::CustomSync(id) => {
                    let handler = self.vm()?.method_registry().resolve_custom_sync(id)?;
                    let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    let result = handler(thread, parameters);
                    validate_custom_return(self, &class, &method, result).await
                }
                BoundIntrinsic::CustomAsync(id) => {
                    let handler = self.vm()?.method_registry().resolve_custom_async(id)?;
                    let parameters = CallerFrame::into_parameters(&mut caller, parameters)?;
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    let result = handler(thread, parameters).await;
                    validate_custom_return(self, &class, &method, result).await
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
                    let _ = monitor_guard.release();
                    return Err(InternalError("Call stack is not available".to_string()));
                };
                let vm = match self.vm() {
                    Ok(vm) => vm,
                    Err(error) => {
                        let _ = monitor_guard.release();
                        return Err(error);
                    }
                };
                let frame_slots = match Frame::stack_slots_for(&method) {
                    Ok(slots) => slots,
                    Err(error) => {
                        let _ = monitor_guard.release();
                        return Err(error);
                    }
                };
                let capacity_check = self
                    .stack
                    .read()
                    .check_capacity(frame_slots, &class, &method);
                if let Err(error) = capacity_check {
                    let _ = monitor_guard.release();
                    return Err(error);
                }
                let arguments = match CallerFrame::drain_values_vec(&mut caller, parameters) {
                    Ok(values) => values,
                    Err(error) => {
                        let _ = monitor_guard.release();
                        return Err(error);
                    }
                };
                let debug_active = !self.debug_exempt && vm.is_debug_active();
                {
                    let mut stack = self.stack.write();
                    let frame = stack.take_frame(&self.thread, &class, &method);
                    stack.push_native(frame, has_return_type, monitor_guard)?;
                }
                if debug_active && vm.jvmti_manager().has_method_events() {
                    vm.jvmti_manager()
                        .fire_event(&crate::jvmti::JvmtiEventData::MethodEntry {
                            thread_id: self.id,
                            class: Arc::clone(&class),
                            method: Arc::clone(&method),
                        });
                }
                let result = {
                    let _restored = caller.as_mut().and_then(CallerFrame::restore);
                    crate::jni::dispatch::invoke_jni_native_method(
                        &vm, &thread, &class, &method, &arguments,
                    )
                    .await
                };
                drop(arguments);
                let debug_exit = !self.debug_exempt && vm.is_debug_active();
                let (_, monitor_result) = if debug_exit {
                    let (was_exc, ret_val) = match &result {
                        Ok(val) => (false, val.clone()),
                        Err(_) => (true, None),
                    };
                    self.pop_frame_releasing_monitor_debug(&vm, was_exc, ret_val)?
                } else {
                    self.pop_frame_releasing_monitor()?
                };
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
            CallerFrame::as_values(caller.as_ref(), &parameters)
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
            let deferred = match caller.as_mut() {
                Some(CallerFrame::Active(active)) => {
                    parameters.initialize(&mut state, &class, &method, Some(&mut active.state))?
                }
                Some(CallerFrame::State(caller_state)) => {
                    parameters.initialize(&mut state, &class, &method, Some(caller_state))?
                }
                Some(CallerFrame::InStack(_)) => parameters.initialize(
                    &mut state,
                    &class,
                    &method,
                    stack.entries.last_mut().and_then(|e| e.state.as_mut()),
                )?,
                None => parameters.initialize(&mut state, &class, &method, None)?,
            };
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
                caller_frame.with_borrowed_stack(*count, gc, |args| try_fast(thread, args))?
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
                    caller_frame.discard_stack(count);
                }
                Ok(Some(Ok(ret.into_opt_value(gc))))
            }
            Err(error) => {
                if let CallParameters::Stack(count) = *parameters
                    && let Some(caller_frame) = caller.as_mut()
                {
                    caller_frame.discard_stack(count);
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
            let popped_by_exc = was_popped_by_exception || monitor_result.is_err();
            jvmti.fire_event(&crate::jvmti::JvmtiEventData::MethodExit {
                thread_id: self.id,
                class: class.clone(),
                method: method.clone(),
                was_popped_by_exception: popped_by_exc,
                return_value: if popped_by_exc { None } else { return_value },
            });
            if jvmti
                .try_thread_state(self.id)
                .is_some_and(|ts| ts.take_frame_pop(popped_index))
            {
                jvmti.fire_event(&crate::jvmti::JvmtiEventData::FramePop {
                    thread_id: self.id,
                    class,
                    method,
                    was_popped_by_exception: popped_by_exc,
                });
            }
        }
        Ok((has_return_type, monitor_result))
    }

    /// Complete a call on the top frame directly inside `self.stack` without leasing or pinning
    /// `ActiveFrame`, dropping any rooted `Value` strictly after releasing the stack lock.
    fn complete_top_call(&self, value: Option<Value>, has_return_type: bool) -> Result<()> {
        let mut deferred = None;
        let result = {
            let mut stack = self.stack.write();
            let entry = stack
                .entries
                .last_mut()
                .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
            let state = entry.state.as_mut().ok_or_else(|| {
                InternalError("Interpreter frame state is already in use".to_owned())
            })?;
            if has_return_type && state.stack.is_unpinned_sync() {
                let fv = value.as_ref().map_or(
                    FrameValue::Object(ristretto_gc::HeapRef::NULL),
                    FrameValue::from_value,
                );
                deferred = value;
                entry.frame.complete_call_frame(state, fv, true)
            } else if !has_return_type {
                deferred = value;
                entry.frame.complete_call(state, None, false)
            } else {
                entry.frame.complete_call(state, value, true)
            }
        };
        drop(deferred);
        result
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
        let is_interpreted = vm
            .compiler()
            .is_none_or(crate::jit::Compiler::is_interpreted);
        let is_initializing = vm.is_initializing();

        // Use the zero-lowering fast stack-bytecode dispatch loop for `-Xint`, mounted
        // continuations, one-shot `VM::initialize()` JDK bootstrap, and cold post-bootstrap frames
        // in native tiered (`batch_compilation`) JIT mode; hot loops (`>= 2048` ops/frame),
        // already-lowered/in-flight methods, and `-Xbatch` frames hand off cleanly to the Stage-3
        // Register-Based Bytecode VM for Tier-0 profiling and Stage-4 OSR/JIT promotion.
        let jit_cold_gate = cfg!(all(
            not(target_family = "wasm"),
            any(
                all(
                    target_arch = "powerpc64",
                    target_endian = "big",
                    target_os = "linux"
                ),
                all(
                    target_arch = "mips",
                    target_endian = "little",
                    target_os = "linux"
                ),
                all(
                    target_endian = "little",
                    target_pointer_width = "64",
                    not(any(
                        target_arch = "mips",
                        target_arch = "mips64",
                        target_os = "dragonfly",
                        target_os = "solaris"
                    ))
                )
            )
        )) && !is_interpreted
            && !in_continuation
            && !is_initializing
            && !vm
                .compiler()
                .is_some_and(crate::jit::Compiler::is_bootstrapping)
            && vm.configuration().batch_compilation();
        // In pure-interpreted mode (`-Xint` or non-JIT targets), promote hot post-bootstrap
        // frames (`>= 2048` ops/frame or already lowered to `RegProgram`) from the stack-based
        // `fast_dispatch` loop into the 3-address superinstruction `reg_vm`.
        let promote_hot_to_reg_vm =
            jit_cold_gate || (is_interpreted && !in_continuation && !is_initializing);

        if !debug
            && !debug_active
            && self.gc_context.is_some()
            && (is_interpreted || in_continuation || is_initializing || jit_cold_gate)
        {
            let allow_inline_calls =
                in_continuation || is_interpreted || is_initializing || jit_cold_gate;
            let cfg = FastDispatchConfig {
                allow_inline_calls,
                allow_inline_intrinsics: !in_continuation,
                finalization_enabled: vm.finalization_enabled(),
                jit_cold_gate,
                promote_hot_to_reg_vm,
            };
            let mut thread_arc: Option<Arc<Self>> = None;
            let mut pending_return: Option<(FrameValue, bool)> = None;
            let mut batch_executed = 0usize;

            loop {
                let exit = {
                    let mut stack = self.stack.write();
                    if let Some((fv, has_return_type)) = pending_return.take() {
                        let entry = stack.entries.last_mut().ok_or_else(|| {
                            InternalError("Interpreter stack unexpectedly empty".to_owned())
                        })?;
                        let state = entry.state.as_mut().ok_or_else(|| {
                            InternalError("Interpreter frame state is already in use".to_owned())
                        })?;
                        if let Err(err) =
                            entry.frame.complete_call_frame(state, fv, has_return_type)
                        {
                            return Ok(InterpreterExit::Boundary(BatchExit::Fault(err)));
                        }
                    }
                    if promote_hot_to_reg_vm && batch_executed >= 2048 {
                        drop(stack);
                        break;
                    }
                    #[cfg(target_family = "wasm")]
                    if crate::fast_jit::wasm_rt::coop_turn_expired() {
                        return Ok(InterpreterExit::Boundary(BatchExit::Yield));
                    }
                    let can_run_fast = stack.top_entry().is_some_and(|top| {
                        top.frame.class_file_ptr() != 0
                            && top.state.as_ref().is_some_and(|s| {
                                s.stack.is_unpinned_sync() && s.locals.is_unpinned_sync()
                            })
                    });
                    if !can_run_fast {
                        drop(stack);
                        break;
                    }
                    let mut budget = self.instruction_budget();
                    crate::frame::fast_dispatch::run_fast_sync_loop(
                        self,
                        vm,
                        &mut stack,
                        &mut budget,
                        base_depth,
                        cfg,
                        &mut batch_executed,
                    )?
                };
                match exit {
                    FastSyncLoopExit::Continue => {
                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                            ExecutionResult::Continue,
                        )));
                    }
                    FastSyncLoopExit::PromoteToRegVm => {
                        break;
                    }
                    FastSyncLoopExit::Completed(value) => {
                        return Ok(InterpreterExit::Completed(value));
                    }
                    FastSyncLoopExit::Boundary(boundary) => {
                        return Ok(InterpreterExit::Boundary(boundary));
                    }
                    FastSyncLoopExit::Fatal(err) => {
                        return Err(err);
                    }
                    FastSyncLoopExit::InlineSyncIntrinsic {
                        func,
                        params,
                        has_return_type,
                        class,
                        method,
                    } => {
                        #[cfg(feature = "execution-profile")]
                        vm.execution_recorder.intrinsic(&class, &method);
                        #[cfg(not(feature = "execution-profile"))]
                        let _ = (&class, &method);
                        let thread = if let Some(arc) = &thread_arc {
                            Arc::clone(arc)
                        } else {
                            let arc = self.thread.upgrade().ok_or_else(|| {
                                InternalError("Call stack is not available".to_owned())
                            })?;
                            thread_arc = Some(Arc::clone(&arc));
                            arc
                        };
                        match func(thread, params) {
                            Ok(value) => {
                                let has_rooted_obj = matches!(value, Some(Value::Object(Some(_))));
                                if has_rooted_obj || self.has_pending_safepoint_or_control() {
                                    if let Err(err) = self.complete_top_call(value, has_return_type)
                                    {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Fault(
                                            err,
                                        )));
                                    }
                                    if self.has_pending_safepoint_or_control() {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                                            ExecutionResult::Continue,
                                        )));
                                    }
                                } else {
                                    let fv = value.as_ref().map_or(
                                        FrameValue::Object(ristretto_gc::HeapRef::NULL),
                                        FrameValue::from_value,
                                    );
                                    pending_return = Some((fv, has_return_type));
                                }
                            }
                            Err(err) => {
                                return Ok(InterpreterExit::Boundary(BatchExit::Fault(err)));
                            }
                        }
                    }
                }
            }
        }

        let mut reg_thread_arc: Option<Arc<Self>> = None;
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
                    crate::reg_vm::RegBatchOutcome::InlineSyncIntrinsic {
                        func,
                        params,
                        has_return_type,
                        class,
                        method,
                    } => {
                        drop(stack);
                        #[cfg(feature = "execution-profile")]
                        vm.execution_recorder.intrinsic(&class, &method);
                        #[cfg(not(feature = "execution-profile"))]
                        let _ = (&class, &method);
                        let thread = if let Some(arc) = &reg_thread_arc {
                            Arc::clone(arc)
                        } else {
                            let arc = self.thread.upgrade().ok_or_else(|| {
                                InternalError("Call stack is not available".to_owned())
                            })?;
                            reg_thread_arc = Some(Arc::clone(&arc));
                            arc
                        };
                        match func(thread, params) {
                            Ok(value) => {
                                remaining = remaining.saturating_sub(1);
                                budget.consume(1);
                                #[cfg(target_family = "wasm")]
                                let wasm_expired = crate::fast_jit::wasm_rt::coop_turn_expired();
                                #[cfg(not(target_family = "wasm"))]
                                let wasm_expired = false;
                                let should_yield =
                                    remaining == 0 || budget.remaining() == 0 || wasm_expired;
                                let has_rooted_obj = matches!(value, Some(Value::Object(Some(_))));
                                if has_rooted_obj || self.has_pending_safepoint_or_control() {
                                    if let Err(err) = self.complete_top_call(value, has_return_type)
                                    {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Fault(
                                            err,
                                        )));
                                    }
                                    if self.has_pending_safepoint_or_control() {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Complete(
                                            ExecutionResult::Continue,
                                        )));
                                    }
                                    if should_yield {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Yield));
                                    }
                                    stack = self.stack.write();
                                } else {
                                    let fv = value.as_ref().map_or(
                                        FrameValue::Object(ristretto_gc::HeapRef::NULL),
                                        FrameValue::from_value,
                                    );
                                    stack = self.stack.write();
                                    let entry = stack.entries.last_mut().ok_or_else(|| {
                                        InternalError(
                                            "Interpreter stack unexpectedly empty".to_owned(),
                                        )
                                    })?;
                                    let state = entry.state.as_mut().ok_or_else(|| {
                                        InternalError(
                                            "Interpreter frame state is already in use".to_owned(),
                                        )
                                    })?;
                                    if let Err(err) =
                                        entry.frame.complete_call_frame(state, fv, has_return_type)
                                    {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Fault(
                                            err,
                                        )));
                                    }
                                    if should_yield {
                                        return Ok(InterpreterExit::Boundary(BatchExit::Yield));
                                    }
                                }
                                continue;
                            }
                            Err(err) => {
                                return Ok(InterpreterExit::Boundary(BatchExit::Fault(err)));
                            }
                        }
                    }
                    #[cfg(any(
                        target_family = "wasm",
                        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
                        all(
                            target_endian = "little",
                            target_pointer_width = "64",
                            not(any(
                                target_arch = "mips",
                                target_arch = "mips64",
                                target_os = "dragonfly",
                                target_os = "solaris"
                            ))
                        )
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
            && let Some(exit_state) = vm.cached_exit_state()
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
            let (debug_active, batch) = {
                let vm = self.vm()?;
                let debug_active = !self.debug_exempt && vm.is_debug_active();
                if debug_active {
                    (true, None)
                } else {
                    (false, Some(self.run_sync_interpreter(&vm, base_depth)))
                }
            };
            let batch = if let Some(batch) = batch {
                batch
            } else {
                match self.debug_before_instruction(base_depth).await? {
                    DebugStepOutcome::Continue => {}
                    DebugStepOutcome::ForceEarlyReturn(value) => {
                        if self
                            .stack
                            .read()
                            .entries
                            .last()
                            .is_some_and(|entry| entry.frame.freeze_final_fields())
                        {
                            std::sync::atomic::fence(Ordering::Release);
                        }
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
                        if let Err(error) = self.complete_top_call(value, has_return_type) {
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
                Ok(InterpreterExit::Boundary(BatchExit::Complete(ExecutionResult::Call(call)))) => {
                    let has_return_type = call.has_return_type;
                    match self.dispatch_method_from_stack(call).await {
                        Ok(DispatchResult::FramePushed) => {}
                        Ok(DispatchResult::Completed(value)) => {
                            if let Err(error) = self.complete_top_call(value, has_return_type) {
                                Box::pin(self.propagate_error(base_depth, error, false)).await?;
                            }
                        }
                        Err(crate::Error::ContinuationYield) => {
                            self.complete_top_call(Some(Value::Int(0)), true)?;
                            self.freeze_innermost_continuation().await?;
                            return Err(crate::Error::ContinuationYield);
                        }
                        Err(crate::Error::ContinuationPreempt { advance_void_call }) => {
                            if advance_void_call {
                                self.complete_top_call(None, false)?;
                            }
                            self.freeze_innermost_continuation().await?;
                            return Err(crate::Error::ContinuationPreempt { advance_void_call });
                        }
                        Err(error) => {
                            Box::pin(self.propagate_error(base_depth, error, false)).await?;
                        }
                    }
                    continue;
                }
                #[cfg(any(
                    target_family = "wasm",
                    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
                    all(
                        target_endian = "little",
                        target_pointer_width = "64",
                        not(any(
                            target_arch = "mips",
                            target_arch = "mips64",
                            target_os = "dragonfly",
                            target_os = "solaris"
                        ))
                    )
                ))]
                Ok(InterpreterExit::Osr { osr_bci }) => {
                    if let Some(osr_outcome) = self.try_execute_osr(osr_bci).await {
                        match osr_outcome {
                            crate::fast_jit::FastOsrOutcome::Completed(Ok(value)) => {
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
                            crate::fast_jit::FastOsrOutcome::Completed(Err(error)) => {
                                Box::pin(self.propagate_error(base_depth, error, true)).await?;
                            }
                            #[cfg(target_family = "wasm")]
                            crate::fast_jit::FastOsrOutcome::CoopResume {
                                frames,
                                initial_error,
                            } => {
                                self.install_osr_coop_frames(frames)?;
                                if let Some(error) = initial_error {
                                    Box::pin(self.propagate_error(base_depth, error, false))
                                        .await?;
                                }
                            }
                        }
                    }
                    continue;
                }
                Ok(InterpreterExit::Boundary(BatchExit::Complete(ExecutionResult::Return(
                    value,
                )))) => {
                    if event_enabled!(Level::DEBUG) {
                        let meta = self
                            .stack
                            .read()
                            .top_entry()
                            .map(|e| (e.frame.class().clone(), e.frame.method().clone()));
                        if let Some((class, method)) = meta {
                            Self::debug_result(&class, &method, &Ok(value.clone()));
                        }
                    }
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
                    if let Err(error) = self.complete_top_call(value, has_return_type) {
                        Box::pin(self.propagate_error(base_depth, error, false)).await?;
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
                    if let Err(error) = self.complete_top_call(value, has_return_type) {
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
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) async fn execute_deopt_frames(
        &self,
        frames: Vec<DeoptFrameInput>,
        hide_top_jit_entry: bool,
    ) -> Result<Option<Value>> {
        self.execute_deopt_frames_with_error(frames, hide_top_jit_entry, None)
            .await
    }

    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) async fn execute_deopt_frames_with_error(
        &self,
        mut frames: Vec<DeoptFrameInput>,
        hide_top_jit_entry: bool,
        initial_error: Option<crate::Error>,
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
            for input in &mut frames {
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
                if input.method.instruction_index(input.bci).is_none() {
                    return Err(InternalError(format!(
                        "Invalid deopt/coop PC {} in {}.{}{}",
                        input.bci,
                        input.class.name(),
                        input.method.name(),
                        input.method.descriptor(),
                    )));
                }
                frame.set_program_counter(input.bci);
                #[cfg(target_family = "wasm")]
                let guard = input.sync_monitor.take().unwrap_or_default();
                #[cfg(not(target_family = "wasm"))]
                let guard = MonitorGuard::default();
                stack.push(frame, state, input.has_return_type, guard, None, None)?;
            }
        }
        // Drop rooted `Value` inputs strictly after `FrameRootScanner` can see the pushed frames.
        drop(frames);
        if let Some(err) = initial_error {
            Box::pin(self.propagate_error(base_depth, err, false)).await?;
        }
        let result = Box::pin(self.run_interpreter(base_depth)).await;
        if result.is_ok() {
            boundary.completed = true;
        }
        result
    }

    /// Replaces the top OSR `is_jit` placeholder entry with reconstructed cooperative-yield
    /// frames so the enclosing `run_interpreter` loop resumes directly at O(1) stack depth.
    #[cfg(target_family = "wasm")]
    fn install_osr_coop_frames(&self, mut frames: Vec<DeoptFrameInput>) -> Result<()> {
        let gc = self.vm()?.garbage_collector().clone();
        {
            let mut stack = self.stack.write();
            let popped_has_return = if stack
                .entries
                .last()
                .is_some_and(|e| e.is_jit && e.state.is_none())
            {
                stack.pop().map(|e| e.has_return_type)
            } else {
                None
            };
            for (idx, input) in frames.iter_mut().enumerate() {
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
                if input.method.instruction_index(input.bci).is_none() {
                    return Err(InternalError(format!(
                        "Invalid OSR coop PC {} in {}.{}{}",
                        input.bci,
                        input.class.name(),
                        input.method.name(),
                        input.method.descriptor(),
                    )));
                }
                frame.set_program_counter(input.bci);
                let guard = input.sync_monitor.take().unwrap_or_default();
                let has_return_type = if idx == 0 {
                    popped_has_return.unwrap_or(input.has_return_type)
                } else {
                    input.has_return_type
                };
                stack.push(frame, state, has_return_type, guard, None, None)?;
            }
        }
        // Drop rooted `Value` inputs strictly after `FrameRootScanner` can see the pushed frames.
        drop(frames);
        Ok(())
    }

    /// Attempts Hot-Loop On-Stack Replacement (OSR) for the current top Register-VM frame at empty-
    /// stack loop header `osr_bci`. Returns `None` if OSR is unavailable/unsupported so the
    /// Register VM continues seamlessly.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[expect(
        clippy::cast_sign_loss,
        reason = "raw 64-bit OSR local cells preserve exact JVM bit patterns"
    )]
    async fn try_execute_osr(&self, osr_bci: usize) -> Option<crate::fast_jit::FastOsrOutcome> {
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

        let result = crate::fast_jit::execute_fast_osr_outcome(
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
        } else if method.is_native() {
            "jni"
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
        let _overflow_reserve = matches!(
            class_name,
            "java/lang/StackOverflowError"
                | "java.lang.StackOverflowError"
                | "java/lang/reflect/InvocationTargetException"
                | "java.lang.reflect.InvocationTargetException"
        )
        .then(|| self.stack_overflow_reserve());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigurationBuilder;
    use crate::configuration::VerifyMode;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::Class;
    use ristretto_gc::GarbageCollector;

    async fn execution_test_class(thread: &Arc<Thread>) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::default();
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let this_class = constant_pool.add_class("ExecutionUnitTestClass")?;
        let code_index = constant_pool.add_utf8("Code")?;
        let name_index = constant_pool.add_utf8("id")?;
        let desc_index = constant_pool.add_utf8("(I)I")?;
        let method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index: desc_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 4,
                max_locals: 2,
                code: vec![Instruction::Iload_0, Instruction::Ireturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool,
                this_class,
                super_class,
                methods: vec![method],
                ..Default::default()
            },
        )?;
        thread.register_class(class.clone()).await?;
        Ok(class)
    }

    async fn execution_test_thread() -> Result<(Arc<VM>, Arc<Thread>)> {
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let cfg = ConfigurationBuilder::new()
            .interpreted(true)
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .build()?;
        let vm = VM::new(cfg).await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);
        Ok((vm, thread))
    }

    #[tokio::test]
    async fn test_caller_frame_variants() -> Result<()> {
        let (_vm, thread) = execution_test_thread().await?;
        let class = execution_test_class(&thread).await?;
        let method = class.try_get_method("id", "(I)I")?;

        // Empty-stack errors for InStack and None.
        assert!(
            CallerFrame::as_values(
                Some(&CallerFrame::InStack(&thread)),
                &CallParameters::Stack(1)
            )
            .is_err()
        );
        let mut empty_in_stack = Some(CallerFrame::InStack(&thread));
        assert!(
            CallerFrame::drain_values_vec(&mut empty_in_stack, CallParameters::Stack(1)).is_err()
        );
        let mut no_caller: Option<CallerFrame<'_, '_>> = None;
        assert!(CallerFrame::drain_values_vec(&mut no_caller, CallParameters::Stack(1)).is_err());

        // Owned and Polymorphic paths with InStack and None.
        let owned = CallParameters::Owned(vec![Value::Int(7)]);
        assert_eq!(
            CallerFrame::as_values(Some(&CallerFrame::InStack(&thread)), &owned)?.as_ref(),
            &[Value::Int(7)]
        );
        assert_eq!(
            CallerFrame::as_values(None, &owned)?.as_ref(),
            &[Value::Int(7)]
        );
        let poly_params = CallerFrame::into_parameters(
            &mut no_caller,
            CallParameters::Polymorphic(
                vec![Value::Int(3)],
                crate::frame::PolymorphicSite::MethodType(Value::Object(None)),
            ),
        )?;
        assert!(poly_params.has_call_site_type());
        let owned_params = CallerFrame::into_parameters(
            &mut no_caller,
            CallParameters::Owned(vec![Value::Int(4)]),
        )?;
        assert!(!owned_params.has_call_site_type());

        // State variant: as_values, push_back_values, drain_values_vec, into_parameters, restore.
        let mut standalone = FrameState::default();
        standalone.reset(&class, &method, [Value::Int(1)])?;
        let mut state_caller = CallerFrame::State(&mut standalone);
        state_caller.push_back_values(vec![Value::Int(11), Value::Int(12)])?;
        assert!(state_caller.restore().is_none());
        assert_eq!(
            CallerFrame::as_values(Some(&state_caller), &CallParameters::Stack(2))?.as_ref(),
            &[Value::Int(11), Value::Int(12)]
        );
        let mut opt_state = Some(state_caller);
        let drained = CallerFrame::drain_values_vec(&mut opt_state, CallParameters::Stack(1))?;
        assert_eq!(drained, vec![Value::Int(12)]);
        let from_stack = CallerFrame::into_parameters(&mut opt_state, CallParameters::Stack(1))?;
        assert_eq!(from_stack.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_caller_frame_in_stack_active_and_complete_top_call() -> Result<()> {
        let (vm, thread) = execution_test_thread().await?;
        let class = execution_test_class(&thread).await?;
        let method = class.try_get_method("id", "(I)I")?;

        assert!(thread.complete_top_call(Some(Value::Int(1)), true).is_err());

        let frame = Arc::new(Frame::new(&Arc::downgrade(&thread), &class, &method));
        let mut stack_state = FrameState::default();
        stack_state.reset(&class, &method, [Value::Int(5)])?;
        thread.stack.write().push(
            frame,
            stack_state,
            true,
            MonitorGuard::default(),
            None,
            None,
        )?;

        // InStack push_back_values, as_values, drain_values_vec, restore.
        let mut in_stack = CallerFrame::InStack(&thread);
        in_stack.push_back_values(vec![Value::Int(21)])?;
        assert!(in_stack.restore().is_none());
        assert_eq!(
            CallerFrame::as_values(Some(&in_stack), &CallParameters::Stack(1))?.as_ref(),
            &[Value::Int(21)]
        );
        let mut opt_in_stack = Some(in_stack);
        assert_eq!(
            CallerFrame::drain_values_vec(&mut opt_in_stack, CallParameters::Stack(1))?,
            vec![Value::Int(21)]
        );

        // Pinned complete_top_call (value + void) and unpinned complete_top_call (value + null).
        thread.complete_top_call(Some(Value::Int(9)), true)?;
        thread.complete_top_call(Some(Value::Int(9)), false)?;
        {
            let mut stack = thread.stack.write();
            let state = stack
                .entries
                .last_mut()
                .and_then(|e| e.state.as_mut())
                .expect("top frame state");
            let _ = state.unpin_for_sync(vm.garbage_collector());
        }
        thread.complete_top_call(Some(Value::Int(10)), true)?;
        thread.complete_top_call(None, true)?;

        // Active variant + state-already-in-use error on complete_top_call.
        let mut active = thread.active_frame()?;
        assert!(thread.complete_top_call(Some(Value::Int(1)), true).is_err());
        {
            let mut active_caller = CallerFrame::Active(&mut active);
            active_caller.push_back_values(vec![Value::Int(31)])?;
            assert_eq!(
                CallerFrame::as_values(Some(&active_caller), &CallParameters::Stack(1))?.as_ref(),
                &[Value::Int(31)]
            );
            {
                let guard = active_caller.restore();
                assert!(guard.is_some());
            }
            let mut opt_active = Some(active_caller);
            assert_eq!(
                CallerFrame::drain_values_vec(&mut opt_active, CallParameters::Stack(1))?,
                vec![Value::Int(31)]
            );
        }
        drop(active);
        let _ = thread.stack.write().pop();
        Ok(())
    }
}
