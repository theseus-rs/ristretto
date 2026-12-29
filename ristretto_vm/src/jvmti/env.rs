//! High-level Rust JVMTI environment (`JvmtiEnv`) exposing inspection and control operations.

use super::capabilities::JvmtiCapabilities;
use super::error::{JvmtiError, JvmtiResult};
use super::events::{
    BreakpointKey, FieldWatchKey, JvmtiEvent, JvmtiEventCallbacks, JvmtiLocation, JvmtiPhase,
    StepDepth, StepSize, StepState,
};
use super::manager::{JvmtiEnvState, JvmtiManager, PendingThreadAction};
use crate::{Thread, VM};
use ahash::AHashSet;
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::Attribute;
use ristretto_classloader::{Class, Field, InitializationState, Method, Value};
use ristretto_types::VM as _;
use std::io::Cursor;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

/// JVMTI version 1.2 constant (`JVMTI_VERSION_1_2`).
pub const JVMTI_VERSION_1_2: u32 = 0x3001_0200;
/// JVMTI version 21 constant (`JVMTI_VERSION_21`).
pub const JVMTI_VERSION_21: u32 = 0x3015_0000;

/// Class status flag: class bytes have been verified.
pub const JVMTI_CLASS_STATUS_VERIFIED: i32 = 1;
/// Class status flag: class has been prepared/linked.
pub const JVMTI_CLASS_STATUS_PREPARED: i32 = 2;
/// Class status flag: class `<clinit>` has completed.
pub const JVMTI_CLASS_STATUS_INITIALIZED: i32 = 4;
/// Class status flag: class initialization failed with an error.
pub const JVMTI_CLASS_STATUS_ERROR: i32 = 8;
/// Class status flag: class is an array class.
pub const JVMTI_CLASS_STATUS_ARRAY: i32 = 16;
/// Class status flag: class is a primitive class.
pub const JVMTI_CLASS_STATUS_PRIMITIVE: i32 = 32;

/// Thread state flag: thread is alive.
pub const JVMTI_THREAD_STATE_ALIVE: i32 = 0x0001;
/// Thread state flag: thread has terminated.
pub const JVMTI_THREAD_STATE_TERMINATED: i32 = 0x0002;
/// Thread state flag: thread is runnable.
pub const JVMTI_THREAD_STATE_RUNNABLE: i32 = 0x0004;
/// Thread state flag: thread is waiting indefinitely.
pub const JVMTI_THREAD_STATE_WAITING_INDEFINITELY: i32 = 0x0010;
/// Thread state flag: thread is waiting with a timeout.
pub const JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT: i32 = 0x0020;
/// Thread state flag: thread is waiting.
pub const JVMTI_THREAD_STATE_WAITING: i32 = 0x0080;
/// Thread state flag: thread is blocked entering a monitor.
pub const JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER: i32 = 0x0400;
/// Thread state flag: thread is suspended by JVMTI/JDWP.
pub const JVMTI_THREAD_STATE_SUSPENDED: i32 = 0x0010_0000;
/// Thread state flag: thread has its interrupt flag set.
pub const JVMTI_THREAD_STATE_INTERRUPTED: i32 = 0x0020_0000;

/// Snapshot of a thread's metadata returned by [`JvmtiEnv::get_thread_info`].
#[derive(Clone, Debug)]
pub struct JvmtiThreadInfo {
    /// Thread name.
    pub name: String,
    /// Thread priority (`1..=10`).
    pub priority: i32,
    /// Whether the thread is a daemon thread.
    pub is_daemon: bool,
    /// Owning `java.lang.ThreadGroup` object, if available.
    pub thread_group: Option<Value>,
    /// Context `java.lang.ClassLoader` object, if available.
    pub context_class_loader: Option<Value>,
}

/// Stack frame descriptor returned by [`JvmtiEnv::get_stack_trace`].
#[derive(Clone, Debug)]
pub struct JvmtiFrameInfo {
    /// Declaring class of the frame's method.
    pub class: Arc<Class>,
    /// Method executing in this frame.
    pub method: Arc<Method>,
    /// Current bytecode offset (PC).
    pub location: usize,
}

/// Local variable metadata entry returned by [`JvmtiEnv::get_local_variable_table`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JvmtiLocalVariableEntry {
    /// First bytecode index where the variable is in scope.
    pub start_location: u64,
    /// Bytecode length of the variable's scope.
    pub length: i32,
    /// Variable name.
    pub name: String,
    /// JVM type descriptor (e.g. `"I"`, `"Ljava/lang/String;"`).
    pub signature: String,
    /// Optional generic signature from `LocalVariableTypeTable`.
    pub generic_signature: Option<String>,
    /// Local variable slot index.
    pub slot: i32,
}

/// Rust JVMTI environment bound to a [`VM`].
///
/// Obtained via [`VM::jvmti_env`]. Supports full inspection, breakpoints, single-stepping, field
/// watchpoints, thread suspension/resume, frame inspection, local variable access, object tagging,
/// and class redefinition.
#[derive(Clone, Debug)]
pub struct JvmtiEnv {
    vm: Weak<VM>,
    manager: Arc<JvmtiManager>,
    state: Arc<JvmtiEnvState>,
}

impl JvmtiEnv {
    pub(crate) fn new(vm: Weak<VM>, manager: Arc<JvmtiManager>) -> Self {
        let state = manager.create_env_state();
        Self { vm, manager, state }
    }

    fn ensure_valid(&self) -> JvmtiResult<Arc<VM>> {
        if self.state.disposed.load(Ordering::Acquire) {
            return Err(JvmtiError::InvalidEnvironment);
        }
        self.vm.upgrade().ok_or(JvmtiError::WrongPhase)
    }

    /// Returns the JVMTI environment's unique identifier.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.state.id
    }

    /// Returns the underlying [`JvmtiManager`].
    pub(crate) fn manager(&self) -> &Arc<JvmtiManager> {
        &self.manager
    }

    /// Returns the supported JVMTI version number.
    #[must_use]
    pub fn version(&self) -> u32 {
        JVMTI_VERSION_21
    }

    /// Returns the current [`JvmtiPhase`].
    #[must_use]
    pub fn phase(&self) -> JvmtiPhase {
        self.manager.phase()
    }

    /// Returns all capabilities supported by this VM.
    #[must_use]
    pub fn potential_capabilities(&self) -> JvmtiCapabilities {
        JvmtiCapabilities::potential()
    }

    /// Returns the capabilities currently possessed by this environment.
    #[must_use]
    pub fn capabilities(&self) -> JvmtiCapabilities {
        *self.state.capabilities.read()
    }

    /// Adds the requested capabilities to this environment.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed or [`JvmtiError::NotAvailable`] if
    /// an unsupported capability is requested.
    pub fn add_capabilities(&self, capabilities: JvmtiCapabilities) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        if !JvmtiCapabilities::potential().contains(capabilities) {
            return Err(JvmtiError::NotAvailable);
        }
        *self.state.capabilities.write() |= capabilities;
        Ok(())
    }

    /// Relinquishes the specified capabilities from this environment.
    pub fn relinquish_capabilities(&self, capabilities: JvmtiCapabilities) {
        self.state.capabilities.write().remove(capabilities);
    }

    /// Stores opaque user data on this environment (`SetEnvironmentLocalStorage`).
    pub fn set_environment_local_storage(&self, data: u64) {
        self.state.local_storage.store(data, Ordering::Release);
    }

    /// Retrieves opaque user data from this environment (`GetEnvironmentLocalStorage`).
    #[must_use]
    pub fn get_environment_local_storage(&self) -> u64 {
        self.state.local_storage.load(Ordering::Acquire)
    }

    /// Registers the event callbacks for this environment.
    pub fn set_event_callbacks(&self, callbacks: JvmtiEventCallbacks) {
        *self.state.callbacks.write() = callbacks;
    }

    /// Enables or disables delivery of `event` globally (`thread_id == None`) or for a specific
    /// thread (`thread_id == Some(id)`).
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if this environment was disposed.
    pub fn set_event_notification_mode(
        &self,
        enabled: bool,
        event: JvmtiEvent,
        thread_id: Option<u64>,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        let bit = event.bit();
        if let Some(tid) = thread_id {
            let mut map = self.state.thread_events.write();
            if enabled {
                *map.entry(tid).or_insert(0) |= bit;
            } else if let Some(mask) = map.get_mut(&tid) {
                *mask &= !bit;
                if *mask == 0 {
                    map.remove(&tid);
                }
            }
        } else if enabled {
            self.state.global_events.fetch_or(bit, Ordering::AcqRel);
        } else {
            self.state.global_events.fetch_and(!bit, Ordering::AcqRel);
        }
        self.manager.recompute_flags();
        Ok(())
    }

    /// Sets a bytecode breakpoint at `(class, method, bci)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidLocation`] if `bci` is not a valid instruction offset, or
    /// [`JvmtiError::Duplicate`] if a breakpoint is already registered there.
    pub fn set_breakpoint(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        bci: usize,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        if method.is_native() || method.instruction_index(bci).is_none() {
            return Err(JvmtiError::InvalidLocation);
        }
        self.manager
            .set_breakpoint(BreakpointKey::new(class, method, bci))
    }

    /// Clears a bytecode breakpoint at `(class, method, bci)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NotFound`] if no breakpoint exists at that location.
    pub fn clear_breakpoint(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
        bci: usize,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        self.manager
            .clear_breakpoint(&BreakpointKey::new(class, method, bci))
    }

    /// Sets a field access watchpoint on `(class, field_name)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidFieldId`] if the field does not exist or
    /// [`JvmtiError::Duplicate`] if already watched.
    pub fn set_field_access_watch(&self, class: &Arc<Class>, field_name: &str) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        if class.declared_field(field_name).is_err() {
            return Err(JvmtiError::InvalidFieldId);
        }
        self.manager
            .set_field_access_watch(FieldWatchKey::new(class.name(), field_name))
    }

    /// Clears a field access watchpoint on `(class, field_name)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NotFound`] if not currently watched.
    pub fn clear_field_access_watch(
        &self,
        class: &Arc<Class>,
        field_name: &str,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        self.manager
            .clear_field_access_watch(&FieldWatchKey::new(class.name(), field_name))
    }

    /// Sets a field modification watchpoint on `(class, field_name)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidFieldId`] if the field does not exist or
    /// [`JvmtiError::Duplicate`] if already watched.
    pub fn set_field_modification_watch(
        &self,
        class: &Arc<Class>,
        field_name: &str,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        if class.declared_field(field_name).is_err() {
            return Err(JvmtiError::InvalidFieldId);
        }
        self.manager
            .set_field_modification_watch(FieldWatchKey::new(class.name(), field_name))
    }

    /// Clears a field modification watchpoint on `(class, field_name)`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NotFound`] if not currently watched.
    pub fn clear_field_modification_watch(
        &self,
        class: &Arc<Class>,
        field_name: &str,
    ) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        self.manager
            .clear_field_modification_watch(&FieldWatchKey::new(class.name(), field_name))
    }

    /// Arms a single-step request on `thread_id` capturing its current stack depth, method, BCI,
    /// and source line.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if the thread is not found.
    pub async fn set_step_request(
        &self,
        thread_id: u64,
        size: StepSize,
        depth: StepDepth,
    ) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let thread = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .map(|handle| handle.thread.clone())
            .ok_or(JvmtiError::InvalidThread)?;
        let (start_depth, start_method_ptr, start_bci, start_line) = thread.debug_top_location();
        let state = self.manager.thread_state(thread_id);
        state.set_step_state(Some(StepState {
            size,
            depth,
            start_depth,
            start_line,
            start_method_ptr,
            start_bci,
            moved: false,
        }));
        self.manager.recompute_flags();
        Ok(())
    }

    /// Clears any active single-step request on `thread_id`.
    pub fn clear_step_request(&self, thread_id: u64) {
        if let Some(state) = self.manager.try_thread_state(thread_id) {
            state.set_step_state(None);
        }
        self.manager.recompute_flags();
    }

    /// Returns all currently live threads in the VM.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub async fn get_all_threads(&self) -> JvmtiResult<Vec<Arc<Thread>>> {
        let vm = self.ensure_valid()?;
        let handles = vm.thread_handles().read().await;
        Ok(handles.values().map(|h| h.thread.clone()).collect())
    }

    /// Returns the JVMTI thread state bitmask for `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if no live thread with `thread_id` exists.
    pub async fn get_thread_state(&self, thread_id: u64) -> JvmtiResult<i32> {
        let vm = self.ensure_valid()?;
        let Some(handle) = vm.thread_handles().get(&thread_id).await else {
            return Ok(JVMTI_THREAD_STATE_TERMINATED);
        };
        let thread = handle.thread.clone();
        let java_obj = thread.java_object().await;
        let raw_status = read_thread_status_field(&java_obj);
        let mut state = if raw_status == 0 {
            JVMTI_THREAD_STATE_ALIVE | JVMTI_THREAD_STATE_RUNNABLE
        } else if (raw_status & JVMTI_THREAD_STATE_TERMINATED) != 0 {
            JVMTI_THREAD_STATE_TERMINATED
        } else {
            JVMTI_THREAD_STATE_ALIVE | raw_status
        };
        if (state
            & (JVMTI_THREAD_STATE_WAITING_INDEFINITELY | JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT))
            != 0
        {
            state |= JVMTI_THREAD_STATE_WAITING;
        }
        if self
            .manager
            .try_thread_state(thread_id)
            .is_some_and(|ts| ts.suspend_count() > 0)
        {
            state |= JVMTI_THREAD_STATE_SUSPENDED;
        }
        if thread.is_interrupted(false) {
            state |= JVMTI_THREAD_STATE_INTERRUPTED;
        }
        Ok(state)
    }

    /// Returns metadata for `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_thread_info(&self, thread_id: u64) -> JvmtiResult<JvmtiThreadInfo> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        let thread = handle.thread.clone();
        let is_daemon = handle.daemon;
        let java_obj = thread.java_object().await;
        let name = read_thread_name(&java_obj).unwrap_or_else(|| {
            // Fall back to internal thread name asynchronously below if needed.
            String::new()
        });
        let name = if name.is_empty() {
            thread.name().await
        } else {
            name
        };
        let (priority, thread_group, context_class_loader) = read_thread_metadata(&java_obj);
        Ok(JvmtiThreadInfo {
            name,
            priority,
            is_daemon,
            thread_group,
            context_class_loader,
        })
    }

    /// Suspends `thread_id` (JVMTI semantics: returns [`JvmtiError::ThreadSuspended`] if already
    /// suspended).
    ///
    /// # Errors
    /// Returns [`JvmtiError::ThreadSuspended`] if the thread is already suspended.
    pub fn suspend_thread(&self, thread_id: u64) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        let state = self.manager.thread_state(thread_id);
        if state.suspend_count() > 0 {
            return Err(JvmtiError::ThreadSuspended);
        }
        state.increment_suspend();
        Ok(())
    }

    /// Returns `true` if `thread_id` is currently parked inside its debugger suspension safepoint.
    #[must_use]
    pub fn is_thread_parked(&self, thread_id: u64) -> bool {
        self.manager
            .try_thread_state(thread_id)
            .is_some_and(|state| state.is_parked())
    }

    /// Resumes `thread_id` (JVMTI semantics: returns [`JvmtiError::ThreadNotSuspended`] if not
    /// suspended).
    ///
    /// # Errors
    /// Returns [`JvmtiError::ThreadNotSuspended`] if the thread is not suspended.
    pub fn resume_thread(&self, thread_id: u64) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        let state = self.manager.thread_state(thread_id);
        if state.decrement_suspend() == 0 {
            return Err(JvmtiError::ThreadNotSuspended);
        }
        Ok(())
    }

    /// Suspends all live threads in the VM.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub async fn suspend_all_threads(&self) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let ids: Vec<u64> = vm.thread_handles().read().await.keys().copied().collect();
        self.manager.suspend_all_threads(&ids);
        Ok(())
    }

    /// Resumes all live threads in the VM.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub async fn resume_all_threads(&self) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let ids: Vec<u64> = vm.thread_handles().read().await.keys().copied().collect();
        self.manager.resume_all_threads(&ids);
        Ok(())
    }

    /// Interrupts `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn interrupt_thread(&self, thread_id: u64) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        // JDK 14 and later read Thread.isInterrupted() from the Java object.
        // Older JDKs use the native interrupt flag for both reads and waits.
        if let Ok(mut object) = handle.thread.java_object().await.as_object_mut() {
            let _ = object.set_value("interrupted", Value::from(true));
        }
        handle.thread.interrupt();
        Ok(())
    }

    /// Asynchronously stops `thread_id` by throwing `exception` on it.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found or
    /// [`JvmtiError::InvalidObject`] if `exception` is null.
    pub async fn stop_thread(&self, thread_id: u64, exception: Value) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        if exception.is_null() {
            return Err(JvmtiError::InvalidObject);
        }
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        self.manager
            .thread_state(thread_id)
            .push_action(PendingThreadAction::AsyncStop(exception));
        handle.thread.interrupt();
        Ok(())
    }

    /// Captures stack frames for `thread_id` starting at `start_depth` (0 = top frame).
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_stack_trace(
        &self,
        thread_id: u64,
        start_depth: usize,
        max_frame_count: usize,
    ) -> JvmtiResult<Vec<JvmtiFrameInfo>> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        let frames = handle.thread.frames().map_err(|_| JvmtiError::Internal)?;
        let total = frames.len();
        if start_depth >= total {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(max_frame_count.min(total - start_depth));
        for frame in frames.iter().rev().skip(start_depth).take(max_frame_count) {
            out.push(JvmtiFrameInfo {
                class: frame.class().clone(),
                method: frame.method().clone(),
                location: frame.program_counter(),
            });
        }
        Ok(out)
    }

    /// Returns the number of frames currently on `thread_id`'s call stack.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_frame_count(&self, thread_id: u64) -> JvmtiResult<usize> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        Ok(handle.thread.debug_frame_count())
    }

    /// Returns the class, method, and BCI at `depth` (0 = top frame) on `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] or [`JvmtiError::NoMoreFrames`].
    pub async fn get_frame_location(
        &self,
        thread_id: u64,
        depth: usize,
    ) -> JvmtiResult<JvmtiLocation> {
        let frames = self.get_stack_trace(thread_id, depth, 1).await?;
        let frame = frames.into_iter().next().ok_or(JvmtiError::NoMoreFrames)?;
        Ok(JvmtiLocation {
            class: frame.class,
            method: frame.method,
            bci: frame.location,
        })
    }

    /// Requests a [`JvmtiEvent::FramePop`] notification when the frame at `depth` (0 = top) pops.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] or [`JvmtiError::NoMoreFrames`].
    pub async fn notify_frame_pop(&self, thread_id: u64, depth: usize) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        let total = handle.thread.debug_frame_count();
        if depth >= total {
            return Err(JvmtiError::NoMoreFrames);
        }
        let stack_index = total - 1 - depth;
        self.manager
            .thread_state(thread_id)
            .add_frame_pop(stack_index);
        self.manager.recompute_flags();
        Ok(())
    }

    /// Pops the top frame of a suspended thread so execution re-invokes the method from its caller.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::ThreadNotSuspended`], or
    /// [`JvmtiError::NoMoreFrames`].
    pub async fn pop_frame(&self, thread_id: u64) -> JvmtiResult<()> {
        self.pop_frames(thread_id, 1).await
    }

    /// Pops `count` frames from a suspended thread (used by both JVMTI `PopFrame` and JDWP
    /// `StackFrame.PopFrames`).
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::ThreadNotSuspended`], or
    /// [`JvmtiError::NoMoreFrames`].
    pub async fn pop_frames(&self, thread_id: u64, count: usize) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        let state = self.manager.thread_state(thread_id);
        if state.suspend_count() == 0 {
            return Err(JvmtiError::ThreadNotSuspended);
        }
        if count == 0 || handle.thread.debug_frame_count() <= count {
            return Err(JvmtiError::NoMoreFrames);
        }
        state.push_action(PendingThreadAction::PopFrames(count));
        Ok(())
    }

    /// Forces the top frame of a suspended thread to return immediately with `value`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::ThreadNotSuspended`], or
    /// [`JvmtiError::NoMoreFrames`].
    pub async fn force_early_return(
        &self,
        thread_id: u64,
        value: Option<Value>,
    ) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        let state = self.manager.thread_state(thread_id);
        if state.suspend_count() == 0 {
            return Err(JvmtiError::ThreadNotSuspended);
        }
        if handle.thread.debug_frame_count() == 0 {
            return Err(JvmtiError::NoMoreFrames);
        }
        state.push_action(PendingThreadAction::ForceEarlyReturn(value));
        Ok(())
    }

    /// Reads local variable `slot` from frame `depth` (0 = top) of `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::NoMoreFrames`], or
    /// [`JvmtiError::InvalidSlot`].
    pub async fn get_local_value(
        &self,
        thread_id: u64,
        depth: usize,
        slot: usize,
    ) -> JvmtiResult<Value> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        handle.thread.debug_get_local(depth, slot)
    }

    /// Writes `value` into local variable `slot` of frame `depth` (0 = top) on `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::NoMoreFrames`], or
    /// [`JvmtiError::InvalidSlot`].
    pub async fn set_local_value(
        &self,
        thread_id: u64,
        depth: usize,
        slot: usize,
        value: Value,
    ) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        handle.thread.debug_set_local(depth, slot, value)
    }

    /// Returns the receiver (`this`, slot 0) for non-static frame `depth` on `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`], [`JvmtiError::NoMoreFrames`], or
    /// [`JvmtiError::InvalidSlot`] if the frame is static.
    pub async fn get_local_instance(&self, thread_id: u64, depth: usize) -> JvmtiResult<Value> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        handle.thread.debug_get_this(depth)
    }

    /// Returns `(monitor_id, object, stack_depth)` for monitors owned by `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_owned_monitor_info(
        &self,
        thread_id: u64,
    ) -> JvmtiResult<Vec<(i64, Value, i32)>> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        Ok(ristretto_types::Thread::held_monitors(&*handle.thread))
    }

    /// Returns the monitor object `thread_id` is currently blocked or waiting on, if any.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_current_contended_monitor(
        &self,
        thread_id: u64,
    ) -> JvmtiResult<Option<Value>> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        Ok(handle
            .thread
            .metrics
            .waiting_monitor()
            .map(|info| info.lock_object))
    }

    /// Returns cumulative CPU/execution time in nanoseconds for `thread_id`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidThread`] if `thread_id` is not found.
    pub async fn get_thread_cpu_time(&self, thread_id: u64) -> JvmtiResult<u64> {
        let vm = self.ensure_valid()?;
        let handle = vm
            .thread_handles()
            .get(&thread_id)
            .await
            .ok_or(JvmtiError::InvalidThread)?;
        Ok(handle
            .thread
            .metrics
            .blocked_time_ns
            .load(Ordering::Relaxed)
            + handle.thread.metrics.waited_time_ns.load(Ordering::Relaxed))
    }

    /// Returns all currently loaded classes across all class loaders in the VM.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub async fn get_loaded_classes(&self) -> JvmtiResult<Vec<Arc<Class>>> {
        let vm = self.ensure_valid()?;
        Ok(collect_loaded_classes(&vm).await)
    }

    /// Returns all classes initiated by or defined in `class_loader` (`None` = bootstrap loader).
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub async fn get_class_loader_classes(
        &self,
        class_loader: Option<&Value>,
    ) -> JvmtiResult<Vec<Arc<Class>>> {
        let vm = self.ensure_valid()?;
        let all = collect_loaded_classes(&vm).await;
        let mut filtered = Vec::new();
        for class in all {
            match class_loader {
                None => {
                    let is_boot = class.class_loader().ok().flatten().is_none_or(|loader| {
                        loader.loader_type()
                            == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
                    });
                    if is_boot {
                        filtered.push(class);
                    }
                }
                Some(target_loader) => {
                    if let Ok(Some(loader)) = class.class_loader()
                        && let Some(loader_obj) = loader.object().await
                        && same_java_object(&loader_obj, target_loader)
                    {
                        filtered.push(class);
                    }
                }
            }
        }
        Ok(filtered)
    }

    /// Returns `(jvm_signature, generic_signature)` for `class`.
    #[must_use]
    pub fn get_class_signature(class: &Class) -> (String, Option<String>) {
        let signature = class_signature(class);
        let generic =
            extract_generic_signature(&class.class_file().attributes, class.constant_pool());
        (signature, generic)
    }

    /// Returns the JVMTI class status bitmask for `class`.
    #[must_use]
    pub fn get_class_status(class: &Class) -> i32 {
        if class.is_primitive() {
            return JVMTI_CLASS_STATUS_PRIMITIVE;
        }
        if class.is_array() {
            return JVMTI_CLASS_STATUS_ARRAY;
        }
        let mut status = 0;
        if class.is_verified_ok() {
            status |= JVMTI_CLASS_STATUS_VERIFIED;
        }
        if class.is_linked() {
            status |= JVMTI_CLASS_STATUS_PREPARED;
        }
        match class.initialization_state() {
            Ok(InitializationState::Initialized) => {
                status |= JVMTI_CLASS_STATUS_VERIFIED
                    | JVMTI_CLASS_STATUS_PREPARED
                    | JVMTI_CLASS_STATUS_INITIALIZED;
            }
            Ok(InitializationState::Failed { .. }) => {
                status |= JVMTI_CLASS_STATUS_ERROR;
            }
            _ => {}
        }
        status
    }

    /// Returns the `SourceFile` attribute value for `class`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::AbsentInformation`] if the class has no `SourceFile` attribute.
    pub fn get_source_file_name(class: &Class) -> JvmtiResult<String> {
        class
            .current_source_file()
            .or_else(|| class.source_file().map(str::to_owned))
            .ok_or(JvmtiError::AbsentInformation)
    }

    /// Returns the `SourceDebugExtension` attribute value for `class`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::AbsentInformation`] if no `SourceDebugExtension` attribute exists.
    pub fn get_source_debug_extension(class: &Class) -> JvmtiResult<String> {
        for attr in &class.class_file().attributes {
            if let Attribute::SourceDebugExtension {
                debug_extension, ..
            } = attr
            {
                return Ok(debug_extension.clone());
            }
        }
        Err(JvmtiError::AbsentInformation)
    }

    /// Returns the raw access flag modifiers for `class`.
    #[must_use]
    pub fn get_class_modifiers(class: &Class) -> u16 {
        class.class_file().access_flags.bits()
    }

    /// Returns all declared fields of `class` in declaration order.
    #[must_use]
    pub fn get_class_fields(class: &Class) -> Vec<Arc<Field>> {
        class.declared_fields()
    }

    /// Returns all declared methods of `class` in declaration order.
    #[must_use]
    pub fn get_class_methods(class: &Class) -> Vec<Arc<Method>> {
        class.methods()
    }

    /// Returns the directly implemented interfaces of `class`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::Internal`] if the interface list cannot be read.
    pub fn get_implemented_interfaces(class: &Class) -> JvmtiResult<Vec<Arc<Class>>> {
        class.interfaces().map_err(|_| JvmtiError::Internal)
    }

    /// Returns `(minor_version, major_version)` of `class`'s class file.
    #[must_use]
    pub fn get_class_version_numbers(class: &Class) -> (u16, u16) {
        let version = &class.class_file().version;
        (version.minor(), version.major())
    }

    /// Returns `(constant_pool_count, raw_constant_pool_bytes)` for `class`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::AbsentInformation`] for primitive/array classes or
    /// [`JvmtiError::Internal`] on serialization failure.
    pub fn get_constant_pool(class: &Class) -> JvmtiResult<(u16, Vec<u8>)> {
        if class.is_primitive() || class.is_array() {
            return Err(JvmtiError::AbsentInformation);
        }
        let mut bytes = Vec::new();
        class
            .constant_pool()
            .to_bytes(&mut bytes)
            .map_err(|_| JvmtiError::Internal)?;
        let Ok(prefix): Result<[u8; 2], _> = bytes.get(..2).unwrap_or_default().try_into() else {
            return Ok((0, Vec::new()));
        };
        let count = u16::from_be_bytes(prefix);
        Ok((count, bytes.split_off(2)))
    }

    /// Returns `(start_pc, line_number)` entries for `method`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NativeMethod`] for native methods or
    /// [`JvmtiError::AbsentInformation`] if no `LineNumberTable` attribute is present.
    pub fn get_line_number_table(method: &Method) -> JvmtiResult<Vec<(usize, usize)>> {
        if method.is_native() {
            return Err(JvmtiError::NativeMethod);
        }
        for attr in method.attributes() {
            if let Attribute::Code { attributes, .. } = attr {
                let mut entries = Vec::new();
                for code_attr in attributes {
                    if let Attribute::LineNumberTable { line_numbers, .. } = code_attr {
                        for entry in line_numbers {
                            entries.push((
                                usize::from(entry.start_pc),
                                usize::from(entry.line_number),
                            ));
                        }
                    }
                }
                if entries.is_empty() {
                    return Err(JvmtiError::AbsentInformation);
                }
                return Ok(entries);
            }
        }
        Err(JvmtiError::AbsentInformation)
    }

    /// Returns the `LocalVariableTable` (merged with `LocalVariableTypeTable` generic signatures)
    /// for `method`.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NativeMethod`] for native methods or
    /// [`JvmtiError::AbsentInformation`] if no `LocalVariableTable` attribute is present.
    pub fn get_local_variable_table(
        class: &Class,
        method: &Method,
    ) -> JvmtiResult<Vec<JvmtiLocalVariableEntry>> {
        if method.is_native() {
            return Err(JvmtiError::NativeMethod);
        }
        let cp = method
            .class_file()
            .map_or_else(|| class.constant_pool(), |cf| &cf.constant_pool);

        let mut vars = Vec::new();
        let mut generic_types = Vec::new();

        for attr in method.attributes() {
            if let Attribute::Code { attributes, .. } = attr {
                for code_attr in attributes {
                    match code_attr {
                        Attribute::LocalVariableTable { variables, .. } => {
                            vars.extend(variables.iter().cloned());
                        }
                        Attribute::LocalVariableTypeTable { variable_types, .. } => {
                            generic_types.extend(variable_types.iter().cloned());
                        }
                        _ => {}
                    }
                }
            }
        }

        if vars.is_empty() {
            return Err(JvmtiError::AbsentInformation);
        }

        let mut entries = Vec::with_capacity(vars.len());
        for var in &vars {
            let name = cp
                .try_get_utf8(var.name_index)
                .map_or_default(ristretto_classfile::JavaStr::to_rust_string);
            let signature = cp
                .try_get_utf8(var.descriptor_index)
                .map_or_default(ristretto_classfile::JavaStr::to_rust_string);
            let generic_signature = generic_types
                .iter()
                .find(|gt| {
                    gt.index == var.index && gt.start_pc == var.start_pc && gt.length == var.length
                })
                .and_then(|gt| cp.try_get_utf8(gt.signature_index).ok())
                .map(ristretto_classfile::JavaStr::to_rust_string);

            entries.push(JvmtiLocalVariableEntry {
                start_location: u64::from(var.start_pc),
                length: i32::from(var.length),
                name,
                signature,
                generic_signature,
                slot: i32::from(var.index),
            });
        }
        Ok(entries)
    }

    /// Serializes `method`'s JVM bytecode array.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NativeMethod`] for native methods or
    /// [`JvmtiError::AbsentInformation`] for abstract methods without a `Code` attribute.
    pub fn get_bytecodes(method: &Method) -> JvmtiResult<Vec<u8>> {
        if method.is_native() {
            return Err(JvmtiError::NativeMethod);
        }
        let code = method.code();
        if code.is_empty() {
            let has_code = method
                .attributes()
                .iter()
                .any(|attr| matches!(attr, Attribute::Code { .. }));
            if !has_code {
                return Err(JvmtiError::AbsentInformation);
            }
            return Ok(Vec::new());
        }
        let mut cursor = Cursor::new(Vec::new());
        for instruction in code {
            instruction
                .to_bytes(&mut cursor)
                .map_err(|_| JvmtiError::Internal)?;
        }
        Ok(cursor.into_inner())
    }

    /// Atomically redefines one or more loaded classes using new classfile bytes.
    ///
    /// # Errors
    /// Returns an appropriate [`JvmtiError`] if validation, parsing, or redefinition fails.
    pub fn redefine_classes(&self, definitions: Vec<(Arc<Class>, Vec<u8>)>) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        if definitions.is_empty() {
            return Ok(());
        }

        let mut prepared = Vec::with_capacity(definitions.len());
        for (class, bytes) in definitions {
            if class.is_primitive() || class.is_array() || class.is_hidden() {
                return Err(JvmtiError::UnmodifiableClass);
            }
            let mut new_cf =
                ClassFile::from_bytes(&bytes).map_err(|_| JvmtiError::InvalidClassFormat)?;
            let supplied_name = new_cf
                .class_name()
                .map_err(|_| JvmtiError::InvalidClassFormat)?;
            if supplied_name != class.name() {
                return Err(JvmtiError::NamesDontMatch);
            }
            new_cf
                .code_source_url
                .clone_from(&class.class_file().code_source_url);
            if let Err(msg) = class.validate_redefinition(&new_cf) {
                return Err(map_redefinition_error(&msg));
            }
            prepared.push((class, new_cf, bytes));
        }

        for (class, new_cf, bytes) in prepared {
            class
                .apply_redefinition(new_cf, Some(Arc::from(bytes)))
                .map_err(|_| JvmtiError::Internal)?;
        }
        vm.invalidate_method_caches();
        Ok(())
    }

    /// Returns the JVMTI object tag associated with `value` (`0` if untagged).
    #[must_use]
    pub fn get_tag(&self, value: &Value) -> i64 {
        self.manager.get_tag(value)
    }

    /// Associates a JVMTI tag with `value` (`0` clears the tag).
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidObject`] if `value` is null or not an object reference.
    pub fn set_tag(&self, value: &Value, tag: i64) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        self.manager.set_tag(value, tag)
    }

    /// Returns all live objects tagged with any tag in `tags`.
    #[must_use]
    pub fn get_objects_with_tags(&self, tags: &[i64]) -> Vec<(i64, Value)> {
        self.manager.get_objects_with_tags(tags)
    }

    /// Triggers garbage collection on the VM.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub fn force_garbage_collection(&self) -> JvmtiResult<()> {
        let vm = self.ensure_valid()?;
        vm.gc();
        Ok(())
    }

    /// Returns all known system property keys.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub fn get_system_properties(&self) -> JvmtiResult<Vec<String>> {
        let vm = self.ensure_valid()?;
        let mut keys: AHashSet<String> = vm.system_properties().keys().cloned().collect();
        for (key, value) in self.manager.system_property_overlay_keys() {
            if value.is_some() {
                keys.insert(key);
            } else {
                keys.remove(&key);
            }
        }
        let mut result: Vec<String> = keys.into_iter().collect();
        result.sort();
        Ok(result)
    }

    /// Reads a system property by key.
    ///
    /// # Errors
    /// Returns [`JvmtiError::NotAvailable`] if the property is not defined.
    pub fn get_system_property(&self, key: &str) -> JvmtiResult<String> {
        let vm = self.ensure_valid()?;
        if let Some(override_val) = self.manager.system_property_override(key) {
            return match override_val {
                super::manager::SystemPropertyOverride::Set(val) => Ok(val),
                super::manager::SystemPropertyOverride::Removed => Err(JvmtiError::NotAvailable),
            };
        }
        vm.system_properties()
            .get(key)
            .cloned()
            .ok_or(JvmtiError::NotAvailable)
    }

    /// Sets or removes a system property override.
    ///
    /// # Errors
    /// Returns [`JvmtiError::InvalidEnvironment`] if disposed.
    pub fn set_system_property(&self, key: &str, value: Option<&str>) -> JvmtiResult<()> {
        let _vm = self.ensure_valid()?;
        self.manager
            .set_system_property_override(key.to_owned(), value.map(str::to_owned));
        Ok(())
    }

    /// Disposes this JVMTI environment and releases its event subscriptions.
    pub fn dispose(&self) {
        self.manager.dispose_env_state(self.state.id);
    }
}

/// Converts a class's internal name into a JVM type signature (e.g. `"Ljava/lang/String;"`, `"[I"`, `"I"`).
#[must_use]
pub(crate) fn class_signature(class: &Class) -> String {
    let name = class.name();
    match name {
        "boolean" => "Z".to_owned(),
        "byte" => "B".to_owned(),
        "char" => "C".to_owned(),
        "short" => "S".to_owned(),
        "int" => "I".to_owned(),
        "long" => "J".to_owned(),
        "float" => "F".to_owned(),
        "double" => "D".to_owned(),
        "void" => "V".to_owned(),
        _ if name.starts_with('[') => name.to_owned(),
        _ => format!("L{name};"),
    }
}

/// Extracts the generic `Signature` attribute string from an attribute list, if present.
#[must_use]
pub(crate) fn extract_generic_signature(
    attributes: &[Attribute],
    constant_pool: &ristretto_classfile::ConstantPool<'_>,
) -> Option<String> {
    for attr in attributes {
        if let Attribute::Signature {
            signature_index, ..
        } = attr
            && let Ok(sig) = constant_pool.try_get_utf8(*signature_index)
        {
            return Some(sig.to_rust_string());
        }
    }
    None
}

/// Collects all unique loaded classes across the VM's class loader hierarchy and custom loaders.
pub(crate) async fn collect_loaded_classes(vm: &VM) -> Vec<Arc<Class>> {
    let mut seen = AHashSet::new();
    let mut classes = Vec::new();

    let mut push_unique = |class: Arc<Class>| {
        let ptr = Arc::as_ptr(&class) as usize;
        if seen.insert(ptr) {
            classes.push(class);
        }
    };

    // Walk built-in loader chain (jar / app -> platform -> bootstrap).
    let mut current = Some(vm.root_class_loader().clone());
    while let Some(loader) = current {
        for class in loader.loaded_classes().await {
            push_unique(class);
        }
        for class in loader.initiated_classes() {
            push_unique(class);
        }
        current = loader.parent().await;
    }

    // Walk custom Java class loaders and canonical class mirrors.
    if let Ok(registry) = ristretto_types::ClassRegistry::for_vm(vm) {
        for loader in registry.all_loaders() {
            for class in loader.loaded_classes().await {
                push_unique(class);
            }
            for class in loader.initiated_classes() {
                push_unique(class);
            }
        }
        for class in registry.all_mirrors() {
            push_unique(class);
        }
    }

    classes
}

fn same_java_object(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(Some(ra)), Value::Object(Some(rb))) => ra.ptr_eq(rb),
        (Value::Object(None), Value::Object(None)) => true,
        _ => false,
    }
}

fn read_thread_status_field(thread_obj: &Value) -> i32 {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return 0;
    };
    if let Ok(holder) = obj.value("holder")
        && let Ok(holder_obj) = holder.as_object_ref()
        && let Ok(status) = holder_obj.value("threadStatus").and_then(|v| v.as_i32())
    {
        return status;
    }
    obj.value("threadStatus")
        .and_then(|v| v.as_i32())
        .unwrap_or(0)
}

fn read_thread_name(thread_obj: &Value) -> Option<String> {
    let obj = thread_obj.as_object_ref().ok()?;
    let name_val = obj.value("name").ok()?;
    if name_val.is_null() {
        return None;
    }
    name_val.as_string().ok()
}

fn read_thread_metadata(thread_obj: &Value) -> (i32, Option<Value>, Option<Value>) {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return (5, None, None);
    };
    let context_cl = obj
        .value("contextClassLoader")
        .ok()
        .filter(|v| !v.is_null());
    if let Ok(holder) = obj.value("holder")
        && let Ok(holder_obj) = holder.as_object_ref()
    {
        let priority = holder_obj
            .value("priority")
            .and_then(|v| v.as_i32())
            .unwrap_or(5);
        let group = holder_obj.value("group").ok().filter(|v| !v.is_null());
        return (priority, group, context_cl);
    }
    let priority = obj.value("priority").and_then(|v| v.as_i32()).unwrap_or(5);
    let group = obj.value("group").ok().filter(|v| !v.is_null());
    (priority, group, context_cl)
}

fn map_redefinition_error(msg: &str) -> JvmtiError {
    if msg.starts_with("class name changed") {
        JvmtiError::NamesDontMatch
    } else if msg.starts_with("superclass changed") || msg.starts_with("interfaces changed") {
        JvmtiError::UnsupportedRedefinitionHierarchyChanged
    } else if msg.starts_with("method added") {
        JvmtiError::UnsupportedRedefinitionMethodAdded
    } else if msg.starts_with("method deleted") {
        JvmtiError::UnsupportedRedefinitionMethodDeleted
    } else if msg.starts_with("class modifiers") {
        JvmtiError::UnsupportedRedefinitionClassModifiersChanged
    } else if msg.starts_with("method modifiers") {
        JvmtiError::UnsupportedRedefinitionMethodModifiersChanged
    } else {
        JvmtiError::UnsupportedRedefinitionSchemaChanged
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classfile::attributes::{
        Attribute, Instruction, LocalVariableTable, LocalVariableTypeTable,
    };
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_8, MethodAccessFlags,
    };
    use ristretto_classloader::{ClassPath, ClassPathEntry, Memory};

    #[expect(
        clippy::too_many_lines,
        reason = "exercises JvmtiEnv inspection, metadata, redefinition, thread, and property paths"
    )]
    #[tokio::test]
    async fn jvmti_env_metadata_threads_redefinition_and_errors() -> crate::Result<()> {
        // Build a synthetic class with SourceDebugExtension, LocalVariableTable, LocalVariableTypeTable,
        // a native method, an abstract method, and a concrete method.
        let mut cp = ConstantPool::new();
        let this_cls = cp.add_class("JvmtiMetaTest")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let code_name = cp.add_utf8("Code")?;
        let lvt_name = cp.add_utf8("LocalVariableTable")?;
        let generic_var_table_name = cp.add_utf8("LocalVariableTypeTable")?;
        let sde_name = cp.add_utf8("SourceDebugExtension")?;
        let var_name = cp.add_utf8("list")?;
        let var_desc = cp.add_utf8("Ljava/util/List;")?;
        let var_sig = cp.add_utf8("Ljava/util/List<Ljava/lang/String;>;")?;

        let concrete = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8("foo")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: vec![
                    Attribute::LocalVariableTable {
                        name_index: lvt_name,
                        variables: vec![LocalVariableTable {
                            start_pc: 0,
                            length: 1,
                            name_index: var_name,
                            descriptor_index: var_desc,
                            index: 0,
                        }],
                    },
                    Attribute::LocalVariableTypeTable {
                        name_index: generic_var_table_name,
                        variable_types: vec![LocalVariableTypeTable {
                            start_pc: 0,
                            length: 1,
                            name_index: var_name,
                            signature_index: var_sig,
                            index: 0,
                        }],
                    },
                ],
            }],
        };
        let native_m = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC
                | MethodAccessFlags::STATIC
                | MethodAccessFlags::NATIVE,
            name_index: cp.add_utf8("nat")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: Vec::new(),
        };
        let abstract_m = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            name_index: cp.add_utf8("abs")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: Vec::new(),
        };
        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::SUPER
                | ClassAccessFlags::ABSTRACT,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![concrete, native_m, abstract_m],
            attributes: vec![Attribute::SourceDebugExtension {
                name_index: sde_name,
                debug_extension: "SMAP\nJvmtiMetaTest.kt".to_owned(),
            }],
            ..Default::default()
        };
        let mut class_bytes = Vec::new();
        cf.to_bytes(&mut class_bytes)?;
        let memory = Memory::new("jvmti-meta");
        memory.add_class(&class_bytes).await?;

        let vm = VM::new(
            ConfigurationBuilder::new()
                .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
                .add_system_property("vm.fallback.prop", "ok")
                .interpreted(true)
                .build()?,
        )
        .await?;
        let thread = vm.primordial_thread().await?;
        let meta_cls = thread.class("JvmtiMetaTest").await?;
        let int_prim = thread.class("int").await?;
        let env = vm.jvmti_env();

        assert!(env.id() > 0);
        assert!(Arc::ptr_eq(env.manager(), vm.jvmti_manager()));

        // Per-thread event notification enable/disable.
        assert!(
            env.set_event_notification_mode(true, JvmtiEvent::SingleStep, Some(1))
                .is_ok()
        );
        assert!(
            env.set_event_notification_mode(false, JvmtiEvent::SingleStep, Some(1))
                .is_ok()
        );

        // Breakpoint & field watch validation errors.
        let nat = meta_cls.try_get_method("nat", "()V")?;
        let abs = meta_cls.try_get_method("abs", "()V")?;
        let foo = meta_cls.try_get_method("foo", "()V")?;
        assert_eq!(
            env.set_breakpoint(&meta_cls, &nat, 0),
            Err(JvmtiError::InvalidLocation)
        );
        assert_eq!(
            env.set_field_access_watch(&meta_cls, "missing"),
            Err(JvmtiError::InvalidFieldId)
        );
        assert_eq!(
            env.set_field_modification_watch(&meta_cls, "missing"),
            Err(JvmtiError::InvalidFieldId)
        );

        // Thread state / suspend / resume / cpu_time / loaded_classes / local frames / pop / force_early_return errors.
        assert_eq!(
            env.get_thread_state(999_999).await,
            Ok(JVMTI_THREAD_STATE_TERMINATED)
        );
        assert!(env.get_thread_state(1).await.is_ok());
        assert!(env.get_thread_cpu_time(1).await.is_ok());
        assert!(env.get_loaded_classes().await.is_ok_and(|c| !c.is_empty()));
        assert_eq!(env.resume_thread(1), Err(JvmtiError::ThreadNotSuspended));
        assert_eq!(
            env.pop_frames(1, 1).await,
            Err(JvmtiError::ThreadNotSuspended)
        );
        assert_eq!(
            env.force_early_return(1, None).await,
            Err(JvmtiError::ThreadNotSuspended)
        );
        assert_eq!(
            env.get_local_value(1, 0, 0).await,
            Err(JvmtiError::NoMoreFrames)
        );
        assert_eq!(
            env.set_local_value(1, 0, 0, Value::Int(1)).await,
            Err(JvmtiError::NoMoreFrames)
        );
        assert!(env.suspend_all_threads().await.is_ok());
        assert_eq!(env.suspend_thread(1), Err(JvmtiError::ThreadSuspended));
        assert_eq!(env.pop_frames(1, 1).await, Err(JvmtiError::NoMoreFrames));
        assert_eq!(
            env.force_early_return(1, None).await,
            Err(JvmtiError::NoMoreFrames)
        );
        assert_eq!(
            env.get_local_value(1, 99, 0).await,
            Err(JvmtiError::NoMoreFrames)
        );
        assert_eq!(
            env.set_local_value(1, 99, 0, Value::Int(1)).await,
            Err(JvmtiError::NoMoreFrames)
        );
        assert!(env.resume_all_threads().await.is_ok());

        // Class & method metadata inspection.
        assert_eq!(
            JvmtiEnv::get_class_status(&int_prim),
            JVMTI_CLASS_STATUS_PRIMITIVE
        );
        assert_eq!(
            JvmtiEnv::get_source_debug_extension(&meta_cls).as_deref(),
            Ok("SMAP\nJvmtiMetaTest.kt")
        );
        assert_eq!(
            JvmtiEnv::get_constant_pool(&int_prim),
            Err(JvmtiError::AbsentInformation)
        );
        assert!(JvmtiEnv::get_constant_pool(&meta_cls).is_ok());
        assert_eq!(
            JvmtiEnv::get_line_number_table(&nat),
            Err(JvmtiError::NativeMethod)
        );
        assert_eq!(
            JvmtiEnv::get_local_variable_table(&meta_cls, &nat),
            Err(JvmtiError::NativeMethod)
        );
        let lvt = JvmtiEnv::get_local_variable_table(&meta_cls, &foo)
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        assert_eq!(lvt.len(), 1);
        assert_eq!(
            lvt.first().and_then(|e| e.generic_signature.as_deref()),
            Some("Ljava/util/List<Ljava/lang/String;>;")
        );
        assert_eq!(JvmtiEnv::get_bytecodes(&nat), Err(JvmtiError::NativeMethod));
        assert_eq!(
            JvmtiEnv::get_bytecodes(&abs),
            Err(JvmtiError::AbsentInformation)
        );
        assert!(JvmtiEnv::get_bytecodes(&foo).is_ok_and(|b| !b.is_empty()));

        // Redefine classes: empty, primitive, bad bytes, wrong name, valid.
        assert!(env.redefine_classes(Vec::new()).is_ok());
        assert_eq!(
            env.redefine_classes(vec![(Arc::clone(&int_prim), vec![])]),
            Err(JvmtiError::UnmodifiableClass)
        );
        assert_eq!(
            env.redefine_classes(vec![(Arc::clone(&meta_cls), vec![0, 1, 2])]),
            Err(JvmtiError::InvalidClassFormat)
        );
        let other_cls = thread.class("java/lang/Object").await?;
        assert_eq!(
            env.redefine_classes(vec![(other_cls, class_bytes.clone())]),
            Err(JvmtiError::NamesDontMatch)
        );
        assert!(env.redefine_classes(vec![(meta_cls, class_bytes)]).is_ok());

        // Class signatures for all primitives + helper error mapper.
        for (prim, expected) in [
            ("boolean", "Z"),
            ("byte", "B"),
            ("char", "C"),
            ("short", "S"),
            ("int", "I"),
            ("long", "J"),
            ("float", "F"),
            ("double", "D"),
            ("void", "V"),
        ] {
            let c = thread.class(prim).await?;
            assert_eq!(class_signature(&c), expected);
        }
        assert_eq!(
            map_redefinition_error("class name changed"),
            JvmtiError::NamesDontMatch
        );
        assert_eq!(
            map_redefinition_error("superclass changed"),
            JvmtiError::UnsupportedRedefinitionHierarchyChanged
        );
        assert_eq!(
            map_redefinition_error("method added"),
            JvmtiError::UnsupportedRedefinitionMethodAdded
        );
        assert_eq!(
            map_redefinition_error("method deleted"),
            JvmtiError::UnsupportedRedefinitionMethodDeleted
        );
        assert_eq!(
            map_redefinition_error("class modifiers changed"),
            JvmtiError::UnsupportedRedefinitionClassModifiersChanged
        );
        assert_eq!(
            map_redefinition_error("method modifiers changed"),
            JvmtiError::UnsupportedRedefinitionMethodModifiersChanged
        );
        assert_eq!(
            map_redefinition_error("field added"),
            JvmtiError::UnsupportedRedefinitionSchemaChanged
        );

        // System properties override/remove + dispose error path.
        assert!(
            env.set_system_property("custom.jvmti.prop", Some("123"))
                .is_ok()
        );
        assert_eq!(
            env.get_system_property("custom.jvmti.prop").as_deref(),
            Ok("123")
        );
        assert!(
            env.get_system_properties()
                .is_ok_and(|p| p.iter().any(|k| k == "custom.jvmti.prop"))
        );
        assert!(env.set_system_property("custom.jvmti.prop", None).is_ok());
        assert_eq!(
            env.get_system_property("custom.jvmti.prop"),
            Err(JvmtiError::NotAvailable)
        );
        assert!(
            env.get_system_properties()
                .is_ok_and(|p| !p.iter().any(|k| k == "custom.jvmti.prop"))
        );
        // Fallback lookup in `vm.system_properties()` + `id()` / `manager()` / per-thread event toggle / step request.
        assert!(env.id() > 0);
        assert!(!env.manager().is_shutting_down());
        assert_eq!(
            env.get_system_property("vm.fallback.prop"),
            Ok("ok".to_owned())
        );
        assert_eq!(
            env.get_system_property("definitely.missing.prop"),
            Err(JvmtiError::NotAvailable)
        );
        assert!(
            env.set_event_notification_mode(true, JvmtiEvent::SingleStep, Some(thread.id()))
                .is_ok()
        );
        assert!(
            env.set_event_notification_mode(false, JvmtiEvent::SingleStep, Some(thread.id()))
                .is_ok()
        );
        env.clear_step_request(thread.id());

        env.dispose();
        assert_eq!(
            env.set_system_property("x", Some("y")),
            Err(JvmtiError::InvalidEnvironment)
        );
        Ok(())
    }
}
