//! Central JVMTI manager coordinating environments, breakpoints, watchpoints, thread suspension,
//! stepping, object tagging, and event dispatch.

use super::capabilities::JvmtiCapabilities;
use super::error::{JvmtiError, JvmtiResult};
use super::events::{
    BreakpointKey, FieldWatchKey, JvmtiEvent, JvmtiEventCallbacks, JvmtiEventData, JvmtiPhase,
    StepState,
};
use ahash::{AHashMap, AHashSet};
use dashmap::DashMap;
use parking_lot::{Condvar, Mutex, RwLock};
use portable_atomic::AtomicU64;
use ristretto_classloader::{Class, GcObjectWeak, Method, Value};
use ristretto_gc::ObjectId;
use ristretto_types::{JvmtiHookRegistry, JvmtiNotifier};
use std::cell::Cell;
use std::collections::VecDeque;

thread_local! {
    /// Nesting depth of `JvmtiManager::fire_event` on the current OS thread so `shutdown()` can
    /// drain every OTHER thread's in-flight callbacks without self-deadlocking if triggered re-entrantly.
    static IN_FIRE_EVENT_DEPTH: Cell<usize> = const { Cell::new(0) };
}
use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use tokio::sync::{Notify, oneshot};

/// Process-wide count of active JVMTI/JDWP field watchpoints across all VMs.
/// Allows the synchronous `try_field` fast path to skip all VM lookups via a single
/// `Relaxed` atomic load when no watchpoints are active.
static ACTIVE_FIELD_WATCH_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` if any VM currently has an active field access or modification watchpoint.
#[inline]
pub(crate) fn any_field_watches_active() -> bool {
    ACTIVE_FIELD_WATCH_COUNT.load(Ordering::Relaxed) != 0
}

/// Error returned from a debugger-initiated method invocation on a suspended thread.
#[derive(Debug)]
pub(crate) enum SuspendedInvokeError {
    /// The invoked Java method threw a `java.lang.Throwable`.
    Exception(Value),
    /// An internal VM error occurred before or during invocation.
    Internal(String),
}

/// Result of a debugger-initiated method invocation on a suspended thread.
pub(crate) type SuspendedInvokeResponse = Result<Option<Value>, SuspendedInvokeError>;

/// Request queued for execution on a suspended Java thread (`InvokeMethod` / `NewInstance`).
#[derive(Debug)]
pub(crate) struct SuspendedInvokeRequest {
    /// Target declaring class.
    pub(crate) class: Arc<Class>,
    /// Target method or constructor.
    pub(crate) method: Arc<Method>,
    /// Arguments (including receiver for instance methods / constructors).
    pub(crate) arguments: Vec<Value>,
    /// If `true`, keep other suspended threads suspended during invocation.
    pub(crate) single_threaded: bool,
    /// Completion channel returning the return value or thrown exception.
    pub(crate) reply: oneshot::Sender<SuspendedInvokeResponse>,
}

/// System property override recorded via JVMTI `SetSystemProperty`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SystemPropertyOverride {
    /// Property overridden to a concrete value.
    Set(String),
    /// Property explicitly cleared/removed.
    Removed,
}

/// Control action delivered asynchronously to a Java thread at an instruction boundary or while
/// suspended.
#[derive(Debug)]
pub(crate) enum PendingThreadAction {
    /// Invoke a Java method on this suspended thread without resuming normal execution.
    Invoke(SuspendedInvokeRequest),
    /// Force the current frame to return immediately with the given value.
    ForceEarlyReturn(Option<Value>),
    /// Pop `count` interpreted frames and rewind the caller's PC to the invoke instruction.
    PopFrames(usize),
    /// Deliver an asynchronous `Throwable` (`ThreadReference.Stop` / JVMTI `StopThread`).
    AsyncStop(Value),
}

/// Per-thread debugging state (suspension, stepping, frame pops, and queued debugger actions).
pub(crate) struct ThreadDebugState {
    suspend_count: AtomicU32,
    parked: AtomicBool,
    suspend_disabled: AtomicU32,
    invoking_depth: AtomicU32,
    has_pending_action: AtomicBool,
    skip_watch_once: AtomicBool,
    frame_generation: AtomicU64,
    wake_notify: Notify,
    parked_notify: Notify,
    pending_actions: Mutex<VecDeque<PendingThreadAction>>,
    step_state: RwLock<Option<StepState>>,
    frame_pops: Mutex<AHashSet<usize>>,
}

impl Debug for ThreadDebugState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadDebugState")
            .field("suspend_count", &self.suspend_count.load(Ordering::Relaxed))
            .field("parked", &self.parked.load(Ordering::Relaxed))
            .field(
                "suspend_disabled",
                &self.suspend_disabled.load(Ordering::Relaxed),
            )
            .field(
                "invoking_depth",
                &self.invoking_depth.load(Ordering::Relaxed),
            )
            .field(
                "frame_generation",
                &self.frame_generation.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl ThreadDebugState {
    fn new(initial_suspend_count: u32) -> Self {
        Self {
            suspend_count: AtomicU32::new(initial_suspend_count),
            parked: AtomicBool::new(false),
            suspend_disabled: AtomicU32::new(0),
            invoking_depth: AtomicU32::new(0),
            has_pending_action: AtomicBool::new(false),
            skip_watch_once: AtomicBool::new(false),
            frame_generation: AtomicU64::new(1),
            wake_notify: Notify::new(),
            parked_notify: Notify::new(),
            pending_actions: Mutex::new(VecDeque::new()),
            step_state: RwLock::new(None),
            frame_pops: Mutex::new(AHashSet::new()),
        }
    }

    /// Returns the current suspend count (`0` means running).
    #[inline]
    pub(crate) fn suspend_count(&self) -> u32 {
        self.suspend_count.load(Ordering::Acquire)
    }

    /// Returns `true` if this thread should pause at the next safepoint/instruction boundary.
    #[inline]
    pub(crate) fn should_suspend(&self) -> bool {
        self.suspend_count.load(Ordering::Acquire) > 0
            && self.invoking_depth.load(Ordering::Acquire) == 0
            && self.suspend_disabled.load(Ordering::Acquire) == 0
    }

    /// Returns `true` if this thread has any queued action waiting to be serviced.
    #[inline]
    pub(crate) fn has_pending_action(&self) -> bool {
        self.has_pending_action.load(Ordering::Acquire)
    }

    /// Returns `true` if the thread is currently parked in the suspension wait loop.
    #[inline]
    pub(crate) fn is_parked(&self) -> bool {
        self.parked.load(Ordering::Acquire)
    }

    /// Returns the current stack-frame generation counter (bumped on every resume).
    #[inline]
    pub(crate) fn frame_generation(&self) -> u64 {
        self.frame_generation.load(Ordering::Acquire)
    }

    /// Increments the suspend count and returns the previous count.
    pub(crate) fn increment_suspend(&self) -> u32 {
        self.suspend_count.fetch_add(1, Ordering::AcqRel)
    }

    /// Decrements the suspend count (saturating at 0) and wakes the thread when it reaches 0.
    /// Returns the previous count.
    pub(crate) fn decrement_suspend(&self) -> u32 {
        let mut prev = self.suspend_count.load(Ordering::Acquire);
        loop {
            if prev == 0 {
                return 0;
            }
            match self.suspend_count.compare_exchange_weak(
                prev,
                prev - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if prev == 1 {
                        self.frame_generation.fetch_add(1, Ordering::AcqRel);
                        self.wake_notify.notify_waiters();
                    }
                    return prev;
                }
                Err(actual) => prev = actual,
            }
        }
    }

    /// Marks the thread as parked or unparked in its suspend loop.
    pub(crate) fn set_parked(&self, parked: bool) {
        self.parked.store(parked, Ordering::Release);
        if parked {
            self.parked_notify.notify_waiters();
        }
    }

    /// Waits for a wake signal (resume, pending action, or shutdown).
    pub(crate) fn wake_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.wake_notify.notified()
    }

    /// Wakes the thread from its suspension wait loop.
    pub(crate) fn wake(&self) {
        self.wake_notify.notify_waiters();
    }

    /// Waits until the thread enters the parked suspend state (or is resumed / timeout).
    pub(crate) fn parked_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.parked_notify.notified()
    }

    /// Enqueues an action for this thread and wakes its suspend loop.
    pub(crate) fn push_action(&self, action: PendingThreadAction) {
        self.pending_actions.lock().push_back(action);
        self.has_pending_action.store(true, Ordering::Release);
        self.wake_notify.notify_waiters();
    }

    /// Pops the next queued action, if any.
    pub(crate) fn pop_action(&self) -> Option<PendingThreadAction> {
        let mut queue = self.pending_actions.lock();
        let action = queue.pop_front();
        if queue.is_empty() {
            self.has_pending_action.store(false, Ordering::Release);
        }
        action
    }

    /// Increments the nested debugger-invocation counter (temporarily bypassing self-suspension).
    pub(crate) fn enter_invoke(&self) {
        self.invoking_depth.fetch_add(1, Ordering::AcqRel);
    }

    /// Decrements the nested debugger-invocation counter.
    pub(crate) fn exit_invoke(&self) {
        self.invoking_depth.fetch_sub(1, Ordering::AcqRel);
    }

    /// Marks that the next field watchpoint check at the current PC should be skipped once
    /// (after pausing prior to a watched instruction).
    pub(crate) fn set_skip_watch_once(&self, skip: bool) {
        self.skip_watch_once.store(skip, Ordering::Release);
    }

    /// Returns `true` if a watchpoint suspension just yielded at the current instruction.
    #[inline]
    pub(crate) fn is_skip_watch_once(&self) -> bool {
        self.skip_watch_once.load(Ordering::Acquire)
    }

    /// Atomically reads and clears the one-shot watchpoint skip flag.
    pub(crate) fn take_skip_watch_once(&self) -> bool {
        self.skip_watch_once.swap(false, Ordering::AcqRel)
    }

    /// Tracks `VirtualThread.notifyJvmtiDisableSuspend(enter)`.
    pub(crate) fn set_suspend_disabled(&self, enter: bool) {
        if enter {
            self.suspend_disabled.fetch_add(1, Ordering::AcqRel);
        } else {
            let mut prev = self.suspend_disabled.load(Ordering::Acquire);
            while prev > 0 {
                match self.suspend_disabled.compare_exchange_weak(
                    prev,
                    prev - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
        }
    }

    /// Installs or clears single-step configuration on this thread.
    pub(crate) fn set_step_state(&self, step: Option<StepState>) {
        *self.step_state.write() = step;
    }

    /// Evaluates whether the active single-step configuration fires at the given location.
    pub(crate) fn check_step(
        &self,
        stack_depth: usize,
        method_ptr: usize,
        bci: usize,
        line: usize,
    ) -> bool {
        let mut guard = self.step_state.write();
        let Some(step) = guard.as_mut() else {
            return false;
        };
        step.should_fire(stack_depth, method_ptr, bci, line)
    }

    /// Registers a `NotifyFramePop` watch at `stack_depth`.
    pub(crate) fn add_frame_pop(&self, stack_depth: usize) {
        self.frame_pops.lock().insert(stack_depth);
    }

    /// Checks and removes a `NotifyFramePop` marker for `stack_depth`.
    pub(crate) fn take_frame_pop(&self, stack_depth: usize) -> bool {
        self.frame_pops.lock().remove(&stack_depth)
    }

    /// Clears all `NotifyFramePop` markers for this thread.
    pub(crate) fn clear_frame_pops(&self) {
        self.frame_pops.lock().clear();
    }

    /// Returns `true` if any `NotifyFramePop` marker is registered on this thread.
    pub(crate) fn has_frame_pops(&self) -> bool {
        !self.frame_pops.lock().is_empty()
    }
}

/// Internal per-environment state backing a [`super::JvmtiEnv`].
pub(crate) struct JvmtiEnvState {
    pub(crate) id: u64,
    pub(crate) disposed: AtomicBool,
    pub(crate) capabilities: RwLock<JvmtiCapabilities>,
    pub(crate) callbacks: RwLock<JvmtiEventCallbacks>,
    pub(crate) global_events: AtomicU64,
    pub(crate) thread_events: RwLock<AHashMap<u64, u64>>,
    pub(crate) local_storage: AtomicU64,
}

impl Debug for JvmtiEnvState {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JvmtiEnvState")
            .field("id", &self.id)
            .field("disposed", &self.disposed.load(Ordering::Relaxed))
            .field("capabilities", &*self.capabilities.read())
            .field("global_events", &self.global_events.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl JvmtiEnvState {
    fn new(id: u64) -> Self {
        Self {
            id,
            disposed: AtomicBool::new(false),
            capabilities: RwLock::new(JvmtiCapabilities::empty()),
            callbacks: RwLock::new(JvmtiEventCallbacks::default()),
            global_events: AtomicU64::new(0),
            thread_events: RwLock::new(AHashMap::new()),
            local_storage: AtomicU64::new(0),
        }
    }

    /// Returns `true` if `event` is enabled globally or for `thread_id`.
    #[inline]
    pub(crate) fn is_event_enabled(&self, event: JvmtiEvent, thread_id: Option<u64>) -> bool {
        if self.disposed.load(Ordering::Acquire) {
            return false;
        }
        let bit = event.bit();
        if (self.global_events.load(Ordering::Acquire) & bit) != 0 {
            return true;
        }
        if let Some(tid) = thread_id
            && let Some(&mask) = self.thread_events.read().get(&tid)
        {
            return (mask & bit) != 0;
        }
        false
    }

    /// Returns the union of all event bits enabled either globally or on any thread.
    fn all_enabled_bits(&self) -> u64 {
        if self.disposed.load(Ordering::Acquire) {
            return 0;
        }
        let mut bits = self.global_events.load(Ordering::Acquire);
        for &mask in self.thread_events.read().values() {
            bits |= mask;
        }
        bits
    }
}

/// Coordination gate used when JDWP starts with `suspend=y` so `VM::invoke_main` waits for the
/// debugger connection and initial `VMStart` suspension before loading the main class.
#[derive(Debug)]
pub(crate) struct JdwpStartGate {
    waiting_for_debugger: AtomicBool,
    released: AtomicBool,
    notify: Notify,
}

impl JdwpStartGate {
    fn new() -> Self {
        Self {
            waiting_for_debugger: AtomicBool::new(false),
            released: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    /// Arms the start gate so `invoke_main` pauses until the debugger connects and signals ready.
    pub(crate) fn arm(&self) {
        self.released.store(false, Ordering::Release);
        self.waiting_for_debugger.store(true, Ordering::Release);
    }

    /// Releases the start gate (after `VMStart` has suspended the primordial thread, or on error).
    pub(crate) fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.waiting_for_debugger.store(false, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Returns `true` if `invoke_main` should wait for the initial debugger handshake.
    #[inline]
    pub(crate) fn is_armed(&self) -> bool {
        self.waiting_for_debugger.load(Ordering::Acquire)
    }

    /// Awaits release of the start gate.
    pub(crate) async fn wait_until_released(&self) {
        loop {
            if !self.waiting_for_debugger.load(Ordering::Acquire)
                || self.released.load(Ordering::Acquire)
            {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.waiting_for_debugger.load(Ordering::Acquire)
                || self.released.load(Ordering::Acquire)
            {
                return;
            }
            notified.await;
        }
    }
}

/// Central per-VM JVMTI runtime manager.
///
/// When no JVMTI or JDWP agent is active, [`Self::is_active`] returns `false` via a single
/// `Relaxed` atomic load so the interpreter and `FastJIT` incur zero debugging overhead.
pub struct JvmtiManager {
    active: AtomicBool,
    has_breakpoints: AtomicBool,
    has_single_step: AtomicBool,
    has_field_watches: AtomicBool,
    has_method_events: AtomicBool,
    has_exception_events: AtomicBool,
    has_class_events: AtomicBool,
    vm_suspend_all_count: AtomicU32,
    suspend_all_lock: Mutex<()>,
    shutting_down: AtomicBool,
    vm_death_emitted: AtomicBool,
    phase: AtomicU8,
    next_env_id: AtomicU64,
    environments: RwLock<Vec<Arc<JvmtiEnvState>>>,
    /// Number of threads currently executing inside [`Self::fire_event`], drained by `shutdown()`
    /// before unloading agent shared libraries (`dlclose`) and freeing `NativeJvmtiEnvBox`es.
    in_flight_events: AtomicUsize,
    in_flight_zero_lock: Mutex<()>,
    in_flight_zero_cvar: Condvar,
    breakpoints: DashMap<BreakpointKey, usize>,
    field_access_watches: DashMap<FieldWatchKey, usize>,
    field_modification_watches: DashMap<FieldWatchKey, usize>,
    thread_states: DashMap<u64, Arc<ThreadDebugState>>,
    object_tags: DashMap<ObjectId, (i64, GcObjectWeak)>,
    system_properties_overlay: DashMap<String, Option<String>>,
    jdwp_start_gate: Arc<JdwpStartGate>,
    #[cfg(not(target_family = "wasm"))]
    jdwp_address: RwLock<Option<std::net::SocketAddr>>,
    #[cfg(not(target_family = "wasm"))]
    jdwp_task: Mutex<Option<tokio::task::AbortHandle>>,
    #[cfg(not(target_family = "wasm"))]
    native_agents: Mutex<Vec<super::native_abi::LoadedNativeAgent>>,
}

impl Default for JvmtiManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for JvmtiManager {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JvmtiManager")
            .field("active", &self.active.load(Ordering::Relaxed))
            .field("phase", &self.phase())
            .field("environments", &self.environments.read().len())
            .field("breakpoints", &self.breakpoints.len())
            .field("field_access_watches", &self.field_access_watches.len())
            .field(
                "field_modification_watches",
                &self.field_modification_watches.len(),
            )
            .finish_non_exhaustive()
    }
}

impl JvmtiManager {
    /// Creates a new inactive `JvmtiManager`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            has_breakpoints: AtomicBool::new(false),
            has_single_step: AtomicBool::new(false),
            has_field_watches: AtomicBool::new(false),
            has_method_events: AtomicBool::new(false),
            has_exception_events: AtomicBool::new(false),
            has_class_events: AtomicBool::new(false),
            vm_suspend_all_count: AtomicU32::new(0),
            suspend_all_lock: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            vm_death_emitted: AtomicBool::new(false),
            phase: AtomicU8::new(JvmtiPhase::Primordial as u8),
            next_env_id: AtomicU64::new(1),
            environments: RwLock::new(Vec::new()),
            in_flight_events: AtomicUsize::new(0),
            in_flight_zero_lock: Mutex::new(()),
            in_flight_zero_cvar: Condvar::new(),
            breakpoints: DashMap::with_shard_amount(4),
            field_access_watches: DashMap::with_shard_amount(4),
            field_modification_watches: DashMap::with_shard_amount(4),
            thread_states: DashMap::with_shard_amount(4),
            object_tags: DashMap::with_shard_amount(4),
            system_properties_overlay: DashMap::with_shard_amount(4),
            jdwp_start_gate: Arc::new(JdwpStartGate::new()),
            #[cfg(not(target_family = "wasm"))]
            jdwp_address: RwLock::new(None),
            #[cfg(not(target_family = "wasm"))]
            jdwp_task: Mutex::new(None),
            #[cfg(not(target_family = "wasm"))]
            native_agents: Mutex::new(Vec::new()),
        }
    }

    /// Single-atomic fast-path check indicating whether any JVMTI/JDWP agent is active.
    #[inline]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether any bytecode breakpoints are set.
    #[inline]
    #[must_use]
    pub fn has_breakpoints(&self) -> bool {
        self.has_breakpoints.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether single-step events are enabled.
    #[inline]
    #[must_use]
    pub fn has_single_step(&self) -> bool {
        self.has_single_step.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether any field access or modification watchpoints exist.
    #[inline]
    #[must_use]
    pub fn has_field_watches(&self) -> bool {
        self.has_field_watches.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether method entry/exit or frame-pop events are enabled.
    #[inline]
    #[must_use]
    pub fn has_method_events(&self) -> bool {
        self.has_method_events.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether exception or exception-catch events are enabled.
    #[inline]
    #[must_use]
    pub fn has_exception_events(&self) -> bool {
        self.has_exception_events.load(Ordering::Relaxed)
    }

    /// Fast-path check indicating whether class load or class prepare events are enabled.
    #[inline]
    #[must_use]
    pub fn has_class_events(&self) -> bool {
        self.has_class_events.load(Ordering::Relaxed)
    }

    /// Returns `true` if the VM is shutting down and suspended threads should exit cleanly.
    #[inline]
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    /// Returns the current [`JvmtiPhase`].
    #[inline]
    #[must_use]
    pub fn phase(&self) -> JvmtiPhase {
        JvmtiPhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    /// Transitions the JVMTI phase.
    pub(crate) fn set_phase(&self, phase: JvmtiPhase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    /// Registers a new environment state and activates JVMTI debugging hooks.
    pub(crate) fn create_env_state(&self) -> Arc<JvmtiEnvState> {
        let id = self.next_env_id.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(JvmtiEnvState::new(id));
        self.environments.write().push(state.clone());
        self.active.store(true, Ordering::Release);
        state
    }

    /// Disposes an environment and recomputes active fast-path flags.
    pub(crate) fn dispose_env_state(&self, env_id: u64) {
        let mut envs = self.environments.write();
        for env in envs.iter() {
            if env.id == env_id {
                env.disposed.store(true, Ordering::Release);
            }
        }
        envs.retain(|env| !env.disposed.load(Ordering::Acquire));
        drop(envs);
        self.recompute_flags();
    }

    /// Recomputes all fast-path atomic flags from current environments, breakpoints, and watches.
    pub(crate) fn recompute_flags(&self) {
        let envs = self.environments.read();
        let mut all_bits = 0u64;
        let has_live_env = !envs.is_empty();
        for env in envs.iter() {
            all_bits |= env.all_enabled_bits();
        }
        drop(envs);

        let has_bp = !self.breakpoints.is_empty();
        let has_step = (all_bits & JvmtiEvent::SingleStep.bit()) != 0
            || self
                .thread_states
                .iter()
                .any(|entry| entry.value().step_state.read().is_some());
        let has_watch =
            !self.field_access_watches.is_empty() || !self.field_modification_watches.is_empty();
        let has_method = (all_bits
            & (JvmtiEvent::MethodEntry.bit()
                | JvmtiEvent::MethodExit.bit()
                | JvmtiEvent::FramePop.bit()))
            != 0
            || self
                .thread_states
                .iter()
                .any(|entry| entry.value().has_frame_pops());
        let has_exc =
            (all_bits & (JvmtiEvent::Exception.bit() | JvmtiEvent::ExceptionCatch.bit())) != 0;
        let has_cls =
            (all_bits & (JvmtiEvent::ClassLoad.bit() | JvmtiEvent::ClassPrepare.bit())) != 0;

        self.has_breakpoints.store(has_bp, Ordering::Release);
        self.has_single_step.store(has_step, Ordering::Release);
        self.has_field_watches.store(has_watch, Ordering::Release);
        self.has_method_events.store(has_method, Ordering::Release);
        self.has_exception_events.store(has_exc, Ordering::Release);
        self.has_class_events.store(has_cls, Ordering::Release);
        self.active.store(has_live_env, Ordering::Release);
    }

    /// Marks the JVMTI manager active (e.g. when JDWP or native agents attach) and binds the
    /// `ristretto_types::JvmtiHookRegistry` notifier so intrinsics forward thread events.
    pub(crate) fn attach_intrinsic_hooks(self: &Arc<Self>, hooks: &JvmtiHookRegistry) {
        let adapter: Arc<dyn JvmtiNotifier> = Arc::new(ManagerHookAdapter {
            manager: Arc::downgrade(self),
        });
        hooks.set_notifier(Some(adapter));
    }

    /// Returns or creates the [`ThreadDebugState`] for `thread_id`.
    pub(crate) fn thread_state(&self, thread_id: u64) -> Arc<ThreadDebugState> {
        if let Some(existing) = self.thread_states.get(&thread_id) {
            return existing.value().clone();
        }
        let _guard = self.suspend_all_lock.lock();
        if let Some(existing) = self.thread_states.get(&thread_id) {
            return existing.value().clone();
        }
        let initial_suspend = self.vm_suspend_all_count.load(Ordering::Acquire);
        let state = Arc::new(ThreadDebugState::new(initial_suspend));
        self.thread_states.insert(thread_id, state.clone());
        state
    }

    /// Returns the existing [`ThreadDebugState`] without creating one.
    pub(crate) fn try_thread_state(&self, thread_id: u64) -> Option<Arc<ThreadDebugState>> {
        self.thread_states
            .get(&thread_id)
            .map(|entry| entry.value().clone())
    }

    /// Removes per-thread debug state once a thread terminates.
    pub(crate) fn remove_thread_state(&self, thread_id: u64) {
        let _guard = self.suspend_all_lock.lock();
        self.thread_states.remove(&thread_id);
    }

    /// Increments the VM-wide suspend-all counter and suspends every known thread in `thread_ids`.
    pub(crate) fn suspend_all_threads(&self, thread_ids: &[u64]) {
        let _guard = self.suspend_all_lock.lock();
        let prev_vm_count = self.vm_suspend_all_count.load(Ordering::Acquire);
        for &tid in thread_ids {
            self.thread_states
                .entry(tid)
                .or_insert_with(|| Arc::new(ThreadDebugState::new(prev_vm_count)));
        }
        self.vm_suspend_all_count.fetch_add(1, Ordering::AcqRel);
        for entry in &self.thread_states {
            entry.value().increment_suspend();
        }
    }

    /// Decrements the VM-wide suspend-all counter and resumes every known thread in `thread_ids`.
    pub(crate) fn resume_all_threads(&self, _thread_ids: &[u64]) {
        let _guard = self.suspend_all_lock.lock();
        let mut prev = self.vm_suspend_all_count.load(Ordering::Acquire);
        while prev > 0 {
            match self.vm_suspend_all_count.compare_exchange_weak(
                prev,
                prev - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
        for entry in &self.thread_states {
            entry.value().decrement_suspend();
        }
    }

    /// Registers a bytecode breakpoint (returns `Duplicate` if already set at the same location).
    pub(crate) fn set_breakpoint(&self, key: BreakpointKey) -> JvmtiResult<()> {
        if self.breakpoints.contains_key(&key) {
            return Err(JvmtiError::Duplicate);
        }
        self.breakpoints.insert(key, 1);
        self.has_breakpoints.store(true, Ordering::Release);
        Ok(())
    }

    /// Registers a bytecode breakpoint with reference counting (used by JDWP when multiple requests
    /// share the same location).
    pub(crate) fn add_breakpoint_ref(&self, key: BreakpointKey) {
        self.breakpoints
            .entry(key)
            .and_modify(|count| *count += 1)
            .or_insert(1);
        self.has_breakpoints.store(true, Ordering::Release);
    }

    /// Clears a bytecode breakpoint (returns `NotFound` if absent).
    pub(crate) fn clear_breakpoint(&self, key: &BreakpointKey) -> JvmtiResult<()> {
        let mut remove = false;
        if let Some(mut entry) = self.breakpoints.get_mut(key) {
            if *entry <= 1 {
                remove = true;
            } else {
                *entry -= 1;
            }
        } else {
            return Err(JvmtiError::NotFound);
        }
        if remove {
            self.breakpoints.remove(key);
        }
        self.has_breakpoints
            .store(!self.breakpoints.is_empty(), Ordering::Release);
        Ok(())
    }

    /// Checks whether a breakpoint exists at `(class, method, bci)`.
    #[inline]
    pub(crate) fn has_breakpoint_at(&self, class: &Class, method: &Method, bci: usize) -> bool {
        if !self.has_breakpoints.load(Ordering::Relaxed) {
            return false;
        }
        let key = BreakpointKey::new(class, method, bci);
        self.breakpoints.contains_key(&key)
    }

    /// Registers a field access watchpoint.
    pub(crate) fn set_field_access_watch(&self, key: FieldWatchKey) -> JvmtiResult<()> {
        if self.field_access_watches.contains_key(&key) {
            return Err(JvmtiError::Duplicate);
        }
        self.field_access_watches.insert(key, 1);
        ACTIVE_FIELD_WATCH_COUNT.fetch_add(1, Ordering::Release);
        self.has_field_watches.store(true, Ordering::Release);
        Ok(())
    }

    /// Increments a reference-counted field access watchpoint (used by JDWP).
    pub(crate) fn add_field_access_watch_ref(&self, key: FieldWatchKey) {
        let mut inserted = false;
        self.field_access_watches
            .entry(key)
            .and_modify(|count| *count += 1)
            .or_insert_with(|| {
                inserted = true;
                1
            });
        if inserted {
            ACTIVE_FIELD_WATCH_COUNT.fetch_add(1, Ordering::Release);
        }
        self.has_field_watches.store(true, Ordering::Release);
    }

    /// Clears a field access watchpoint.
    pub(crate) fn clear_field_access_watch(&self, key: &FieldWatchKey) -> JvmtiResult<()> {
        let mut remove = false;
        if let Some(mut entry) = self.field_access_watches.get_mut(key) {
            if *entry <= 1 {
                remove = true;
            } else {
                *entry -= 1;
            }
        } else {
            return Err(JvmtiError::NotFound);
        }
        if remove && self.field_access_watches.remove(key).is_some() {
            ACTIVE_FIELD_WATCH_COUNT.fetch_sub(1, Ordering::Release);
        }
        self.has_field_watches.store(
            !self.field_access_watches.is_empty() || !self.field_modification_watches.is_empty(),
            Ordering::Release,
        );
        Ok(())
    }

    /// Checks whether a field access watchpoint is active on `(class_name, field_name)`.
    #[inline]
    pub(crate) fn is_field_access_watched(&self, class_name: &str, field_name: &str) -> bool {
        if self.field_access_watches.is_empty() {
            return false;
        }
        self.field_access_watches
            .contains_key(&FieldWatchKey::new(class_name, field_name))
    }

    /// Registers a field modification watchpoint.
    pub(crate) fn set_field_modification_watch(&self, key: FieldWatchKey) -> JvmtiResult<()> {
        if self.field_modification_watches.contains_key(&key) {
            return Err(JvmtiError::Duplicate);
        }
        self.field_modification_watches.insert(key, 1);
        ACTIVE_FIELD_WATCH_COUNT.fetch_add(1, Ordering::Release);
        self.has_field_watches.store(true, Ordering::Release);
        Ok(())
    }

    /// Increments a reference-counted field modification watchpoint (used by JDWP).
    pub(crate) fn add_field_modification_watch_ref(&self, key: FieldWatchKey) {
        let mut inserted = false;
        self.field_modification_watches
            .entry(key)
            .and_modify(|count| *count += 1)
            .or_insert_with(|| {
                inserted = true;
                1
            });
        if inserted {
            ACTIVE_FIELD_WATCH_COUNT.fetch_add(1, Ordering::Release);
        }
        self.has_field_watches.store(true, Ordering::Release);
    }

    /// Clears a field modification watchpoint.
    pub(crate) fn clear_field_modification_watch(&self, key: &FieldWatchKey) -> JvmtiResult<()> {
        let mut remove = false;
        if let Some(mut entry) = self.field_modification_watches.get_mut(key) {
            if *entry <= 1 {
                remove = true;
            } else {
                *entry -= 1;
            }
        } else {
            return Err(JvmtiError::NotFound);
        }
        if remove && self.field_modification_watches.remove(key).is_some() {
            ACTIVE_FIELD_WATCH_COUNT.fetch_sub(1, Ordering::Release);
        }
        self.has_field_watches.store(
            !self.field_access_watches.is_empty() || !self.field_modification_watches.is_empty(),
            Ordering::Release,
        );
        Ok(())
    }

    /// Checks whether a field modification watchpoint is active on `(class_name, field_name)`.
    #[inline]
    pub(crate) fn is_field_modification_watched(&self, class_name: &str, field_name: &str) -> bool {
        if self.field_modification_watches.is_empty() {
            return false;
        }
        self.field_modification_watches
            .contains_key(&FieldWatchKey::new(class_name, field_name))
    }

    /// Dispatches a JVMTI event synchronously to every environment that has enabled it.
    pub(crate) fn fire_event(&self, event: &JvmtiEventData) {
        struct InFlightGuard<'a>(&'a JvmtiManager);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                IN_FIRE_EVENT_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
                let prev = self.0.in_flight_events.fetch_sub(1, Ordering::AcqRel);
                if prev == 1 {
                    let _guard = self.0.in_flight_zero_lock.lock();
                    self.0.in_flight_zero_cvar.notify_all();
                }
            }
        }
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        // Increment in-flight counter BEFORE re-checking `active` so `shutdown()`'s store-release
        // (`active = false`) + drain loop cannot race with a thread entering `callbacks.dispatch`.
        self.in_flight_events.fetch_add(1, Ordering::AcqRel);
        IN_FIRE_EVENT_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        let _in_flight = InFlightGuard(self);
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let kind = event.event_kind();
        let thread_id = event.thread_id();
        let envs: Vec<Arc<JvmtiEnvState>> = self.environments.read().clone();
        for env in envs {
            if env.is_event_enabled(kind, thread_id) {
                let callbacks = env.callbacks.read().clone();
                callbacks.dispatch(event);
            }
        }
    }

    /// Emits `VmDeath` at most once and transitions phase to [`JvmtiPhase::Dead`].
    pub(crate) fn fire_vm_death_once(&self) {
        if self
            .vm_death_emitted
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.fire_event(&JvmtiEventData::VmDeath);
            self.set_phase(JvmtiPhase::Dead);
        }
    }

    /// Gets the JVMTI tag associated with a Java object (`0` if untagged or null).
    #[must_use]
    pub(crate) fn get_tag(&self, value: &Value) -> i64 {
        let Value::Object(Some(gc_obj)) = value else {
            return 0;
        };
        self.object_tags
            .get(&gc_obj.identity())
            .map_or(0, |entry| entry.value().0)
    }

    /// Sets or clears (`tag == 0`) the JVMTI tag associated with a Java object.
    pub(crate) fn set_tag(&self, value: &Value, tag: i64) -> JvmtiResult<()> {
        let Value::Object(Some(gc_obj)) = value else {
            return Err(JvmtiError::InvalidObject);
        };
        let id = gc_obj.identity();
        if tag == 0 {
            self.object_tags.remove(&id);
        } else {
            self.object_tags.insert(id, (tag, gc_obj.downgrade()));
        }
        Ok(())
    }

    /// Returns all still-live tagged objects whose tag is present in `tags`.
    #[must_use]
    pub(crate) fn get_objects_with_tags(&self, tags: &[i64]) -> Vec<(i64, Value)> {
        let mut results = Vec::new();
        let mut stale = Vec::new();
        for entry in &self.object_tags {
            let (tag, weak) = entry.value();
            if let Some(strong) = weak.upgrade() {
                if tags.contains(tag) {
                    results.push((*tag, Value::Object(Some(strong))));
                }
            } else {
                stale.push(*entry.key());
            }
        }
        for id in stale {
            self.object_tags.remove(&id);
        }
        results
    }

    /// Looks up a system property override set via JVMTI `SetSystemProperty`.
    #[must_use]
    pub(crate) fn system_property_override(&self, key: &str) -> Option<SystemPropertyOverride> {
        self.system_properties_overlay.get(key).map(|entry| {
            entry
                .value()
                .clone()
                .map_or(SystemPropertyOverride::Removed, SystemPropertyOverride::Set)
        })
    }

    /// Records a system property override via JVMTI `SetSystemProperty`.
    pub(crate) fn set_system_property_override(&self, key: String, value: Option<String>) {
        self.system_properties_overlay.insert(key, value);
    }

    /// Returns all keys present in the JVMTI system property overlay.
    #[must_use]
    pub(crate) fn system_property_overlay_keys(&self) -> Vec<(String, Option<String>)> {
        self.system_properties_overlay
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect()
    }

    /// Returns the JDWP start gate used when `suspend=y`.
    pub(crate) fn jdwp_start_gate(&self) -> &Arc<JdwpStartGate> {
        &self.jdwp_start_gate
    }

    /// Stores the bound JDWP listening socket address (non-wasm).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn set_jdwp_address(&self, addr: Option<std::net::SocketAddr>) {
        *self.jdwp_address.write() = addr;
    }

    /// Returns the actual bound JDWP socket address, if listening (non-wasm).
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn jdwp_address(&self) -> Option<std::net::SocketAddr> {
        *self.jdwp_address.read()
    }

    /// Stores the JDWP background server task abort handle (non-wasm).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn set_jdwp_task(&self, handle: tokio::task::AbortHandle) {
        let prev = self.jdwp_task.lock().replace(handle);
        if let Some(prev) = prev {
            prev.abort();
        }
    }

    /// Records a loaded native JVMTI agent library so `Agent_OnUnload` runs on VM teardown.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn register_native_agent(&self, agent: super::native_abi::LoadedNativeAgent) {
        self.native_agents.lock().push(agent);
    }

    /// Shuts down all JVMTI/JDWP state cleanly so `VM::drop` never deadlocks or leaks roots.
    pub(crate) fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.jdwp_start_gate.release();
        self.fire_vm_death_once();

        for entry in &self.thread_states {
            entry.value().wake();
        }

        // Disable event dispatch and mark all environments disposed BEFORE draining in-flight
        // callbacks and unloading native agent libraries (`dlclose`) so no concurrent thread can
        // invoke a callback in unmapped memory or dereference a freed `NativeJvmtiEnvBox`.
        self.active.store(false, Ordering::Release);
        {
            let mut envs = self.environments.write();
            for env in envs.iter() {
                env.disposed.store(true, Ordering::Release);
            }
            envs.clear();
        }
        let self_depth = IN_FIRE_EVENT_DEPTH.with(Cell::get);
        {
            let mut guard = self.in_flight_zero_lock.lock();
            while self.in_flight_events.load(Ordering::Acquire) > self_depth {
                self.in_flight_zero_cvar.wait(&mut guard);
            }
        }

        let removed_watches =
            self.field_access_watches.len() + self.field_modification_watches.len();
        self.object_tags.clear();
        self.breakpoints.clear();
        self.field_access_watches.clear();
        self.field_modification_watches.clear();
        if removed_watches > 0 {
            let _ =
                ACTIVE_FIELD_WATCH_COUNT.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    Some(cur.saturating_sub(removed_watches))
                });
        }
        self.has_field_watches.store(false, Ordering::Release);

        #[cfg(not(target_family = "wasm"))]
        {
            let handle = self.jdwp_task.lock().take();
            if let Some(handle) = handle {
                handle.abort();
            }
            let agents: Vec<_> = self.native_agents.lock().drain(..).collect();
            for agent in agents {
                agent.unload();
            }
        }
    }
}

#[derive(Debug)]
struct ManagerHookAdapter {
    manager: std::sync::Weak<JvmtiManager>,
}

impl JvmtiNotifier for ManagerHookAdapter {
    fn on_thread_start(&self, thread_id: u64, thread_object: Value) {
        if let Some(manager) = self.manager.upgrade() {
            // Ensure the new thread inherits any active VM-wide suspend count.
            let _ = manager.thread_state(thread_id);
            manager.fire_event(&JvmtiEventData::ThreadStart {
                thread_id,
                thread_object,
            });
        }
    }

    fn on_thread_end(&self, thread_id: u64, thread_object: Value) {
        if let Some(manager) = self.manager.upgrade() {
            manager.fire_event(&JvmtiEventData::ThreadEnd {
                thread_id,
                thread_object,
            });
            manager.remove_thread_state(thread_id);
        }
    }

    fn on_virtual_thread_start(&self, carrier_thread_id: u64, virtual_thread: Value) {
        if let Some(manager) = self.manager.upgrade() {
            manager.fire_event(&JvmtiEventData::VirtualThreadStart {
                carrier_thread_id,
                virtual_thread,
            });
        }
    }

    fn on_virtual_thread_end(&self, carrier_thread_id: u64, virtual_thread: Value) {
        if let Some(manager) = self.manager.upgrade() {
            manager.fire_event(&JvmtiEventData::VirtualThreadEnd {
                carrier_thread_id,
                virtual_thread,
            });
        }
    }

    fn on_virtual_thread_mount(&self, carrier_thread_id: u64, virtual_thread: Value, hide: bool) {
        if let Some(manager) = self.manager.upgrade() {
            manager.fire_event(&JvmtiEventData::VirtualThreadMount {
                carrier_thread_id,
                virtual_thread,
                hide,
            });
        }
    }

    fn on_virtual_thread_unmount(&self, carrier_thread_id: u64, virtual_thread: Value, hide: bool) {
        if let Some(manager) = self.manager.upgrade() {
            manager.fire_event(&JvmtiEventData::VirtualThreadUnmount {
                carrier_thread_id,
                virtual_thread,
                hide,
            });
        }
    }

    fn on_virtual_thread_disable_suspend(&self, carrier_thread_id: u64, enter: bool) {
        if let Some(manager) = self.manager.upgrade() {
            manager
                .thread_state(carrier_thread_id)
                .set_suspend_disabled(enter);
        }
    }

    fn on_virtual_thread_hide_frames(&self, _carrier_thread_id: u64, _hide: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_watches_last_until_the_final_matching_request_is_cleared() {
        let manager = JvmtiManager::new();
        let field = FieldWatchKey::new("example/Counter", "value");
        manager.set_field_access_watch(field.clone()).unwrap();
        manager.add_field_access_watch_ref(field.clone());
        manager.add_field_modification_watch_ref(field.clone());
        manager.add_field_modification_watch_ref(field.clone());
        assert_eq!(
            manager.set_field_access_watch(field.clone()),
            Err(JvmtiError::Duplicate)
        );
        assert_eq!(
            manager.set_field_modification_watch(field.clone()),
            Err(JvmtiError::Duplicate)
        );
        manager.clear_field_access_watch(&field).unwrap();
        manager.clear_field_modification_watch(&field).unwrap();
        assert!(manager.is_field_access_watched("example/Counter", "value"));
        assert!(manager.is_field_modification_watched("example/Counter", "value"));
        assert!(!manager.is_field_access_watched("example/Other", "value"));
        manager.clear_field_access_watch(&field).unwrap();
        assert!(!manager.is_field_access_watched("example/Counter", "value"));
        assert!(manager.has_field_watches());
        assert_eq!(
            manager.clear_field_access_watch(&field),
            Err(JvmtiError::NotFound)
        );
        manager.clear_field_modification_watch(&field).unwrap();
        assert!(!manager.has_field_watches());
        assert_eq!(
            manager.clear_field_modification_watch(&field),
            Err(JvmtiError::NotFound)
        );
    }

    #[test]
    fn nested_suspensions_preserve_frames_until_the_last_resume() {
        let manager = JvmtiManager::new();
        let original = manager.thread_state(1);
        let initial_generation = original.frame_generation();
        manager.suspend_all_threads(&[1]);
        manager.suspend_all_threads(&[1]);
        let late = manager.thread_state(2);
        assert_eq!(late.suspend_count(), 2);
        original.set_suspend_disabled(true);
        original.set_suspend_disabled(true);
        original.set_suspend_disabled(false);
        assert!(!original.should_suspend());
        assert!(late.should_suspend());
        original.enter_invoke();
        original.set_suspend_disabled(false);
        assert!(!original.should_suspend());
        original.exit_invoke();
        assert!(original.should_suspend());
        manager.resume_all_threads(&[1, 2]);
        assert_eq!(original.frame_generation(), initial_generation);
        assert_eq!(late.suspend_count(), 1);
        assert!(original.should_suspend());
        manager.resume_all_threads(&[1, 2]);
        assert!(!late.should_suspend());
        assert!(!original.should_suspend());
        assert_eq!(original.frame_generation(), initial_generation + 1);
    }

    #[tokio::test]
    async fn manager_tags_breakpoints_hooks_and_debug() -> crate::Result<()> {
        let (vm, _thread, class) = crate::test::class().await?;
        let method = class.try_get_method("test", "()V")?;
        let manager = Arc::new(JvmtiManager::new());

        assert!(format!("{manager:?}").contains("JvmtiManager"));
        assert!(!manager.has_breakpoints());

        let bp = BreakpointKey::new(&class, &method, 0);
        assert!(manager.set_breakpoint(bp.clone()).is_ok());
        assert!(manager.has_breakpoints());
        assert_eq!(
            manager.set_breakpoint(bp.clone()),
            Err(JvmtiError::Duplicate)
        );
        assert!(manager.clear_breakpoint(&bp).is_ok());
        assert_eq!(manager.clear_breakpoint(&bp), Err(JvmtiError::NotFound));
        assert!(!manager.has_breakpoints());

        // Object tags: null error, set/get/query/clear.
        assert_eq!(manager.get_tag(&Value::Object(None)), 0);
        assert_eq!(
            manager.set_tag(&Value::Object(None), 1),
            Err(JvmtiError::InvalidObject)
        );
        let arr = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::from(vec![1i32]),
        );
        assert!(manager.set_tag(&arr, 77).is_ok());
        assert_eq!(manager.get_tag(&arr), 77);
        assert_eq!(manager.get_objects_with_tags(&[77]).len(), 1);
        assert!(manager.set_tag(&arr, 0).is_ok());
        assert_eq!(manager.get_tag(&arr), 0);

        // `remove_thread_state`, `set_jdwp_task` replacement, Debug impls, and `JvmtiDebugHook` events.
        let def_mgr = JvmtiManager::default();
        assert!(!def_mgr.is_shutting_down());
        let env_state = manager.create_env_state();
        assert!(format!("{env_state:?}").contains("JvmtiEnvState"));
        let ts = manager.thread_state(55);
        assert!(format!("{ts:?}").contains("ThreadDebugState"));
        let _notified = ts.parked_notified();
        ts.add_frame_pop(1);
        ts.clear_frame_pops();
        manager.remove_thread_state(55);
        let fw = FieldWatchKey::new(class.name(), "dummyField");
        assert!(manager.set_field_access_watch(fw).is_ok());
        assert!(any_field_watches_active());
        #[cfg(not(target_family = "wasm"))]
        {
            let t1 = tokio::spawn(async { std::future::pending::<()>().await });
            let t2 = tokio::spawn(async { std::future::pending::<()>().await });
            manager.set_jdwp_task(t1.abort_handle());
            manager.set_jdwp_task(t2.abort_handle());
        }

        let hook = ManagerHookAdapter {
            manager: Arc::downgrade(&manager),
        };
        hook.on_thread_end(55, Value::Object(None));
        hook.on_virtual_thread_start(1, Value::Object(None));
        hook.on_virtual_thread_end(1, Value::Object(None));
        hook.on_virtual_thread_mount(1, Value::Object(None), false);
        hook.on_virtual_thread_unmount(1, Value::Object(None), false);
        hook.on_virtual_thread_disable_suspend(1, true);
        hook.on_virtual_thread_disable_suspend(1, false);
        hook.on_virtual_thread_hide_frames(1, true);
        manager.shutdown();
        Ok(())
    }
}
