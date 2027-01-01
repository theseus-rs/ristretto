mod class_loading;
#[path = "continuation.rs"]
mod continuation;
mod debug;
mod execution;
#[path = "explicit_monitors.rs"]
mod explicit_monitors;
#[cfg(not(target_family = "wasm"))]
mod hrtimer;
#[path = "instrumentation.rs"]
mod instrumentation;
mod stack;
#[cfg(all(test, any(not(target_family = "wasm"), target_os = "wasi")))]
#[path = "synchronized_method_tests.rs"]
mod synchronized_method_tests;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod verification;

pub(crate) use continuation::clear_registry as clear_continuations;
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
pub(crate) use stack::DeoptFrameInput;
pub(crate) use stack::{
    ClassRefBundle, InlineReturnOutcome, InstructionBudget, JavaStack, MonitorGuard, StackEntry,
    StackOverflowReserve,
};
#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
))]
pub(crate) use stack::{LazyShadowGuardAction, LazyShadowSegment};

use crate::Error::InternalError;
use crate::JavaError::RuntimeException;
use crate::configuration::{DEFAULT_MAX_JAVA_STACK_SIZE, JAVA_STACK_SLOT_SIZE};
use crate::frame::{CallParameters, MethodCall};
use crate::{Frame, Result, VM};
use continuation::MountedContinuation;
use explicit_monitors::ExplicitMonitors;
#[cfg(not(target_family = "wasm"))]
use hrtimer as native_hrtimer;
use portable_atomic::AtomicU64;
use ristretto_classfile::JavaStr;
#[cfg(all(test, any(not(target_family = "wasm"), target_os = "wasi")))]
use ristretto_classfile::MethodAccessFlags;
use ristretto_classloader::{Class, Method, Value};
#[cfg(not(target_family = "wasm"))]
use stack::ParkedFlagGuard;
#[cfg(all(test, not(target_family = "wasm")))]
use stack::STACK_OVERFLOW_RESERVE_SLOTS;
use stack::{
    ActiveFrame, DispatchResult, ExecutionBoundary, INSTRUCTION_YIELD_COUNT, InterpreterExit,
    NativeReentryGuard, ParkState, PrivilegedFrame, RestoredActiveFrameGuard, ThreadControlState,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::{Instant, timeout_at};

/// A thread is a single sequential flow of control within a program. It has its own call stack
/// and program counter.
///
/// # References
/// - [JVMS §2.5.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.5.2)
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
pub struct Thread {
    id: u64,
    logical_thread_id: AtomicU64,
    vm: Weak<VM>,
    finalization_enabled: bool,
    monitor_registry: Option<Arc<ristretto_types::monitor::MonitorRegistry>>,
    vm_metrics: Option<Arc<ristretto_types::VmMetrics>>,
    vm_exit_state: Option<Arc<ristretto_types::VmExitState>>,
    thread: Weak<Self>,
    name: Arc<RwLock<String>>,
    carrier_object: Arc<RwLock<Value>>,
    carrier_object_header: std::sync::atomic::AtomicPtr<ristretto_gc::ObjectHeader>,
    current_thread: Arc<RwLock<Value>>,
    current_thread_header: std::sync::atomic::AtomicPtr<ristretto_gc::ObjectHeader>,
    scoped_value_cache: Arc<RwLock<Value>>,
    mounted_continuations: parking_lot::RwLock<Vec<MountedContinuation>>,
    privileged_frames: parking_lot::RwLock<Vec<PrivilegedFrame>>,
    next_privileged_token: AtomicUsize,
    pin_count: AtomicU32,
    stack: parking_lot::RwLock<JavaStack>,
    instruction_yield_count: AtomicU32,
    explicit_monitors: ExplicitMonitors,
    gc_context: Option<ristretto_gc::ExecutionContext>,
    /// Tracks (loader, name) pairs currently being loaded on this thread, preventing infinite
    /// recursion when `loadClass()` internally triggers further class resolution.
    /// Uses `std::sync::Mutex` (not tokio) so it can be accessed from `Drop`.
    java_cl_loading: Mutex<HashSet<(ristretto_gc::ObjectId, String)>>,
    transforming_classes: Mutex<HashSet<(Option<ristretto_gc::ObjectId>, String)>>,
    verifying_classes: Mutex<HashSet<usize>>,
    signed_jar_verifying: Mutex<HashSet<usize>>,
    checking_package_access: Mutex<HashSet<String>>,
    park_state: ParkState,
    thread_control: ThreadControlState,
    debug_exempt: bool,
    pub(crate) metrics: ristretto_types::ThreadMetrics,
}

impl Thread {
    /// Returns this thread's registered GC execution context, if enabled.
    #[inline]
    pub(crate) fn gc_context(&self) -> Option<&ristretto_gc::ExecutionContext> {
        self.gc_context.as_ref()
    }

    /// Returns a weak self-reference to this thread.
    #[inline]
    pub(crate) fn weak_self(&self) -> &Weak<Self> {
        &self.thread
    }

    /// Records an active native Fast-JIT shadow-frame chain lazily on `self.stack` without
    /// walking the chain or checking out `Frame` objects from the pool.
    #[cfg(all(
        not(target_family = "wasm"),
        any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
    ))]
    #[inline]
    pub(crate) fn push_lazy_shadow_segment(
        &self,
        shadow_frame_top: usize,
        entry_shadow_frame_top: usize,
        exclude_top_frame: bool,
    ) -> LazyShadowGuardAction {
        let mut stack = self.stack.write();
        let base_entry_len = stack.entries.len();
        let seg = LazyShadowSegment {
            base_entry_len,
            shadow_frame_top,
            entry_shadow_frame_top,
            exclude_top_frame,
        };
        if let Some(last) = stack.lazy_shadows.last_mut()
            && last.base_entry_len == base_entry_len
            && last.entry_shadow_frame_top == entry_shadow_frame_top
        {
            let prev = *last;
            *last = seg;
            return LazyShadowGuardAction::Restore(prev);
        }
        stack.lazy_shadows.push(seg);
        LazyShadowGuardAction::Pop
    }

    /// Reverts a lazy shadow segment pushed by [`Self::push_lazy_shadow_segment`].
    #[cfg(all(
        not(target_family = "wasm"),
        any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
    ))]
    #[inline]
    pub(crate) fn pop_lazy_shadow_segment(&self, action: LazyShadowGuardAction) {
        let mut stack = self.stack.write();
        match action {
            LazyShadowGuardAction::Noop => {}
            LazyShadowGuardAction::Pop => {
                let _ = stack.lazy_shadows.pop();
            }
            LazyShadowGuardAction::Restore(prev) => {
                if let Some(last) = stack.lazy_shadows.last_mut() {
                    *last = prev;
                }
            }
        }
    }

    /// Synchronizes active direct-JIT and inlined `FastShadowFrame`s onto this thread's Java call
    /// stack across a slow-path or exception boundary so `Throwable.fillInStackTrace()`,
    /// `StackWalker`, and `@CallerSensitive` lookups observe exact classes, methods, and BCIs.
    ///
    /// Updates the existing entry frame's PC to `entry_bci` (if provided) and pushes `extra_frames`
    /// in outermost-to-innermost order, returning the number of frames pushed.
    #[cfg(target_family = "wasm")]
    pub(crate) fn sync_fast_shadow_frames(
        &self,
        entry_bci: Option<usize>,
        extra_frames: &[(Arc<Class>, Arc<Method>, usize)],
    ) -> usize {
        let mut stack = self.stack.write();
        if let Some(bci) = entry_bci
            && let Some(top) = stack.entries.last()
        {
            top.frame.set_program_counter(bci);
        }
        for (class, method, bci) in extra_frames {
            let frame = stack.take_frame(&self.thread, class, method);
            frame.set_program_counter(*bci);
            stack.push_fast_shadow_frame(frame);
        }
        extra_frames.len()
    }

    /// Pops `pushed` mirrored frames previously added by [`Self::sync_fast_shadow_frames`].
    #[cfg(target_family = "wasm")]
    pub(crate) fn unsync_fast_shadow_frames(&self, pushed: usize) {
        if pushed == 0 {
            return;
        }
        let mut stack = self.stack.write();
        for _ in 0..pushed {
            if let Some(entry) = stack.pop() {
                stack.recycle(entry.frame, entry.state);
            }
        }
    }

    /// Create a new thread.
    #[must_use]
    pub fn new(vm: &Weak<VM>, id: u64) -> Arc<Self> {
        Self::new_inner(vm, id, false)
    }

    /// Creates an internal debugger helper thread exempt from JVMTI/JDWP events and suspension.
    #[must_use]
    pub(crate) fn new_debug_exempt(vm: &Weak<VM>, id: u64) -> Arc<Self> {
        Self::new_inner(vm, id, true)
    }

    /// Returns `true` if this thread is an internal debugger helper exempt from debug hooks.
    #[inline]
    pub(crate) const fn is_debug_exempt(&self) -> bool {
        self.debug_exempt
    }

    #[expect(
        clippy::too_many_lines,
        reason = "initializes Thread fields, cached VM handles, GC context, and frame root scanner"
    )]
    fn new_inner(vm: &Weak<VM>, id: u64, debug_exempt: bool) -> Arc<Self> {
        let vm_ref = vm.clone();
        let vm_strong = vm.upgrade();
        let max_stack_size = vm_strong
            .as_ref()
            .map_or(DEFAULT_MAX_JAVA_STACK_SIZE, |vm| {
                vm.configuration().max_java_stack_size()
            });
        let finalization_enabled = vm_strong
            .as_ref()
            .is_some_and(|vm| ristretto_types::VM::finalization_enabled(vm.as_ref()));
        let monitor_registry = vm_strong
            .as_ref()
            .map(|vm| Arc::clone(vm.monitor_registry_arc()));
        let vm_metrics = vm_strong.as_ref().map(|vm| Arc::clone(vm.metrics_arc()));
        let vm_exit_state = vm_strong
            .as_ref()
            .and_then(|vm| vm.cached_exit_state().cloned());
        let gc_context = vm_strong.and_then(|vm| {
            let gc = vm.garbage_collector();
            gc.execution_contexts_enabled()
                .then(|| gc.register_context())
        });
        let max_stack_slots = max_stack_size / JAVA_STACK_SLOT_SIZE;
        let name = format!("Thread-{id}");
        let java_object = Value::Object(None);
        let thread = Arc::new_cyclic(|thread| Self {
            id,
            logical_thread_id: AtomicU64::new(id),
            vm: vm_ref,
            finalization_enabled,
            monitor_registry,
            vm_metrics,
            vm_exit_state,
            thread: thread.clone(),
            name: Arc::new(RwLock::new(name)),
            carrier_object: Arc::new(RwLock::new(java_object.clone())),
            carrier_object_header: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            current_thread: Arc::new(RwLock::new(java_object)),
            current_thread_header: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            scoped_value_cache: Arc::new(RwLock::new(Value::Object(None))),
            mounted_continuations: parking_lot::RwLock::new(Vec::new()),
            privileged_frames: parking_lot::RwLock::new(Vec::new()),
            next_privileged_token: AtomicUsize::new(0),
            pin_count: AtomicU32::new(0),
            stack: parking_lot::RwLock::new(JavaStack::new(max_stack_slots)),
            instruction_yield_count: AtomicU32::new(0),
            explicit_monitors: ExplicitMonitors::default(),
            gc_context,
            java_cl_loading: Mutex::new(HashSet::new()),
            transforming_classes: Mutex::new(HashSet::new()),
            verifying_classes: Mutex::new(HashSet::new()),
            signed_jar_verifying: Mutex::new(HashSet::new()),
            checking_package_access: Mutex::new(HashSet::new()),
            park_state: ParkState::new(),
            thread_control: ThreadControlState::default(),
            debug_exempt,
            metrics: ristretto_types::ThreadMetrics::new(),
        });
        if let Some(context) = &thread.gc_context {
            let weak_thread = Arc::downgrade(&thread);
            #[cfg(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
            let weak_slot = Arc::downgrade(context.slot());
            let scanner: ristretto_gc::handshake::FrameRootScanner = Box::new(move |visitor| {
                if let Some(thread) = weak_thread.upgrade() {
                    let stack = thread.stack.read();
                    for entry in &stack.entries {
                        Self::visit_unloadable_frame_class(entry.frame.class(), visitor);
                        if let Some(state) = &entry.state {
                            state.visit_roots(visitor);
                        }
                    }
                    thread.explicit_monitors.visit_roots(visitor);
                    stack.reg_window.visit_roots(visitor);
                }
                #[cfg(any(
                    target_family = "wasm",
                    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
                if let Some(slot) = weak_slot.upgrade() {
                    let top = slot.shadow_frame_top.load(Ordering::Acquire);
                    if !top.is_null() {
                        crate::fast_jit::visit_fast_shadow_frame_class_mirrors(top, visitor);
                    }
                }
            });
            if let Ok(mut guard) = context.slot().frame_root_scanner.lock() {
                *guard = Some(scanner);
            }
        }
        thread
    }

    /// Visits the defining `Class` mirror (and non-weak-hidden custom `ClassLoader`) of an
    /// active unloadable frame so executing methods cannot have their class unloaded mid-frame.
    fn visit_unloadable_frame_class(
        frame_class: &Class,
        visitor: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
        if !frame_class.is_unloadable() {
            return;
        }
        let mirror = frame_class.mirror_header_raw();
        if !mirror.is_null() {
            visitor(mirror);
        }
        if !frame_class.is_weak_hidden()
            && let Ok(Some(loader)) = frame_class.class_loader()
        {
            let lhdr = loader.object_header_raw();
            if !lhdr.is_null() {
                visitor(lhdr);
            }
        }
    }

    /// Get the identifier of the carrier thread.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Get the logical thread identifier used for monitor ownership and locking.
    #[inline]
    pub fn logical_thread_id(&self) -> u64 {
        self.logical_thread_id.load(Ordering::Acquire)
    }

    /// Record a bytecode and return whether the executor should yield.
    ///
    /// Async handlers also consume budget because awaiting a ready future does not yield.
    #[cfg(test)]
    pub(crate) fn record_instruction(&self) -> bool {
        let count = self
            .instruction_yield_count
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        count.is_multiple_of(INSTRUCTION_YIELD_COUNT)
    }

    #[cfg(test)]
    pub(crate) fn instruction_count(&self) -> u32 {
        self.instruction_yield_count.load(Ordering::Relaxed)
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn stack_for_test(&self) -> &parking_lot::RwLock<JavaStack> {
        &self.stack
    }

    pub(crate) fn instruction_budget(&self) -> InstructionBudget<'_> {
        let count = self.instruction_yield_count.load(Ordering::Relaxed);
        InstructionBudget {
            thread: self,
            remaining: INSTRUCTION_YIELD_COUNT - count % INSTRUCTION_YIELD_COUNT,
            consumed: 0,
        }
    }

    /// Returns true if a GC handshake safepoint or thread-control event is pending.
    #[inline]
    pub(crate) fn has_pending_safepoint_or_control(&self) -> bool {
        self.has_thread_control_event()
            || self
                .gc_context
                .as_ref()
                .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
    }

    /// Get the virtual machine that owns the thread.
    ///
    /// # Errors
    ///
    /// if the virtual machine cannot be accessed.
    pub fn vm(&self) -> Result<Arc<VM>> {
        match self.vm.upgrade() {
            Some(vm) => Ok(vm),
            None => Err(InternalError("VM is not available".to_string())),
        }
    }

    /// Get the name of the thread.
    pub async fn name(&self) -> String {
        let name = self.name.read().await;
        name.clone()
    }

    /// Set the name of the thread.
    pub async fn set_name<S: AsRef<str>>(&self, name: S) {
        let new_name = name.as_ref();
        let mut name = self.name.write().await;
        *name = new_name.to_string();
    }

    /// Get the Java object for the currently mounted logical thread (`Thread.currentThread()`).
    pub async fn java_object(&self) -> Value {
        let object = self.current_thread.read().await;
        object.clone()
    }

    /// Synchronously reads the Java thread object if the lock is uncontended.
    pub(crate) fn try_java_object_sync(&self) -> Option<Value> {
        self.current_thread.try_read().ok().map(|obj| obj.clone())
    }

    /// Lock-free fast path returning the currently mounted logical `java.lang.Thread` object
    /// (`Thread.currentThread()`) when already initialized.
    #[inline]
    pub(crate) fn java_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        let ptr = self.current_thread_header.load(Ordering::Acquire);
        (!ptr.is_null()).then_some(ristretto_classloader::BorrowedReturn::PinnedHeader(ptr))
    }

    /// Lock-free fast path returning the platform carrier `java.lang.Thread` object
    /// (`Thread.currentCarrierThread()`) when already initialized.
    #[inline]
    pub(crate) fn carrier_object_fast_return(
        &self,
    ) -> Option<ristretto_classloader::BorrowedReturn> {
        let ptr = self.carrier_object_header.load(Ordering::Acquire);
        (!ptr.is_null()).then_some(ristretto_classloader::BorrowedReturn::PinnedHeader(ptr))
    }

    /// Non-blocking fast path returning the carrier thread's `ScopedValue` cache array.
    #[inline]
    pub(crate) fn scoped_value_cache_fast_return(
        &self,
    ) -> Option<ristretto_classloader::BorrowedReturn> {
        let cache = self.scoped_value_cache.try_read().ok()?;
        match &*cache {
            Value::Object(None) => Some(ristretto_classloader::BorrowedReturn::Null),
            Value::Object(Some(obj)) => {
                Some(ristretto_classloader::BorrowedReturn::Object(obj.clone()))
            }
            _ => None,
        }
    }

    /// Set the carrier Java thread object for this platform thread.
    pub async fn set_java_object(&self, new_java_object: Value) {
        // Clear cached raw header pointers before dropping previous rooted Values so concurrent
        // lock-free readers fall back cleanly until the replacement is rooted in place.
        self.carrier_object_header
            .store(std::ptr::null_mut(), Ordering::Release);
        self.current_thread_header
            .store(std::ptr::null_mut(), Ordering::Release);
        {
            let mut carrier = self.carrier_object.write().await;
            *carrier = new_java_object.clone();
        }
        {
            let mut current = self.current_thread.write().await;
            *current = new_java_object;
            let new_header = match &*current {
                Value::Object(Some(obj)) => obj.header_ptr(),
                _ => std::ptr::null_mut(),
            };
            self.carrier_object_header
                .store(new_header, Ordering::Release);
            self.current_thread_header
                .store(new_header, Ordering::Release);
        }
        self.logical_thread_id.store(self.id, Ordering::Release);
    }

    /// Get the underlying platform carrier Java thread object (`Thread.currentCarrierThread()`).
    pub async fn carrier_object(&self) -> Value {
        let object = self.carrier_object.read().await;
        object.clone()
    }

    /// Set the currently mounted logical Java thread (`Thread.setCurrentThread(Thread)`).
    pub async fn set_current_thread(&self, new_current_thread: Value) {
        let is_carrier = {
            let carrier = self.carrier_object.read().await;
            match (&*carrier, &new_current_thread) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => {
                    a.as_handle_i64() == b.as_handle_i64()
                }
                (_, Value::Object(None)) => true,
                _ => false,
            }
        };
        let logical_id = if is_carrier {
            self.id
        } else {
            let vt_tid = new_current_thread
                .as_object_ref()
                .ok()
                .and_then(|obj| obj.value("tid").ok())
                .and_then(|v| v.as_i64().ok())
                .filter(|&tid| tid > 0)
                .map(i64::cast_unsigned)
                .or_else(|| {
                    if let Value::Object(Some(reference)) = &new_current_thread {
                        Some(reference.as_handle_i64().cast_unsigned())
                    } else {
                        None
                    }
                })
                .unwrap_or(self.id);
            (1u64 << 63) | (vt_tid & !(1u64 << 63))
        };
        self.current_thread_header
            .store(std::ptr::null_mut(), Ordering::Release);
        {
            let mut current = self.current_thread.write().await;
            *current = new_current_thread;
            let new_header = match &*current {
                Value::Object(Some(obj)) => obj.header_ptr(),
                _ => std::ptr::null_mut(),
            };
            self.current_thread_header
                .store(new_header, Ordering::Release);
        }
        self.logical_thread_id.store(logical_id, Ordering::Release);
    }

    /// Get the carrier thread's `ScopedValue` cache array (`Thread.scopedValueCache()`).
    pub async fn scoped_value_cache(&self) -> Value {
        let cache = self.scoped_value_cache.read().await;
        cache.clone()
    }

    /// Set the carrier thread's `ScopedValue` cache array (`Thread.setScopedValueCache(Object[])`).
    pub async fn set_scoped_value_cache(&self, new_cache: Value) {
        let mut cache = self.scoped_value_cache.write().await;
        *cache = new_cache;
    }

    /// Walk the current thread's call stack top-to-bottom to locate the innermost `ScopedValue`
    /// bindings snapshot (`Thread.findScopedValueBindings()`).
    ///
    /// # Errors
    ///
    /// if the stack cannot be inspected.
    pub fn find_scoped_value_bindings(&self) -> Result<Value> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let entries = stack.entries.get(start_depth..).unwrap_or(&[]);
        for entry in entries.iter().rev() {
            let class_name = entry.frame.class().name();
            let method_name = entry.frame.method().name();
            if method_name == "runWith"
                && matches!(
                    class_name,
                    "java/lang/ScopedValue$Carrier" | "java/lang/Thread"
                )
                && let Some(state) = &entry.state
                && let Ok(snapshot) = state.locals.get_object(1)
            {
                return Ok(Value::Object(snapshot));
            }
        }
        Ok(Value::Object(None))
    }

    /// Get the frames in the thread.
    ///
    /// # Errors
    ///
    /// if the frames cannot be accessed.
    pub fn frames(&self) -> Result<Vec<Arc<Frame>>> {
        Ok(self.stack.read().frames_materialized(&self.thread))
    }

    /// Push a native privileged frame boundary (Java <= 11 `AccessController.doPrivileged` or
    /// VM-internal privileged operations) onto this thread's privileged stack.
    pub fn push_privileged_frame(
        &self,
        caller_class: Option<Arc<Class>>,
        context: Option<Value>,
    ) -> usize {
        let frame_depth = self.stack.read().materialized_frame_count();
        let token = self.next_privileged_token.fetch_add(1, Ordering::Relaxed) + 1;
        self.privileged_frames.write().push(PrivilegedFrame {
            token,
            frame_depth,
            caller_class,
            context,
        });
        token
    }

    /// Pop the privileged frame boundary identified by `token`.
    pub fn pop_privileged_frame(&self, token: usize) {
        let mut frames = self.privileged_frames.write();
        if let Some(pos) = frames.iter().rposition(|frame| frame.token == token) {
            frames.remove(pos);
        }
    }

    /// Return the frame index of the innermost active privileged boundary (`doPrivileged` or
    /// `executePrivileged`) within the current continuation/thread stack, if any.
    pub fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let total = stack.materialized_frame_count();
        let native_depth = self
            .privileged_frames
            .read()
            .iter()
            .rev()
            .find(|pf| pf.frame_depth >= start_depth && pf.frame_depth <= total)
            .map(|pf| pf.frame_depth);
        let java_depth = {
            let frames = stack.frames_materialized(&self.thread);
            frames
                .get(start_depth..frames.len())
                .and_then(|slice| {
                    slice.iter().rposition(|frame| {
                        frame.class().name() == "java/security/AccessController"
                            && frame.method().name() == "executePrivileged"
                    })
                })
                .map(|offset| start_depth + offset)
        };
        match (native_depth, java_depth) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Capture the current thread's access-control stack snapshot for
    /// `AccessController.getStackAccessControlContext()`.
    ///
    /// # Errors
    ///
    /// if the stack cannot be inspected.
    #[expect(
        clippy::too_many_lines,
        reason = "walks Java frames and interleaved native lazy Fast-JIT shadow segments in reverse"
    )]
    pub fn access_control_stack(&self) -> Result<ristretto_types::AccessControlStack> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let privileged = self.privileged_frames.read();
        let total_entries = stack.materialized_frame_count();
        let active_pf = privileged
            .iter()
            .rev()
            .find(|pf| pf.frame_depth >= start_depth && pf.frame_depth <= total_entries);

        let mut result = ristretto_types::AccessControlStack::default();

        if let Some(pf) = active_pf
            && pf.frame_depth == total_entries
        {
            result.is_privileged = true;
            result.privileged_context.clone_from(&pf.context);
            if let Some(caller) = &pf.caller_class {
                result.classes.push(caller.clone());
            }
            return Ok(result);
        }

        let stop_depth = active_pf.map_or(start_depth, |pf| pf.frame_depth);
        let mut cur_depth = total_entries;
        #[cfg(all(
            not(target_family = "wasm"),
            any(
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
        ))]
        let mut seg_end = stack.lazy_shadows.len();
        for (i, entry) in stack.entries.iter().enumerate().rev() {
            #[cfg(all(
                not(target_family = "wasm"),
                any(
                    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
            ))]
            {
                let depth_after = i + 1;
                while let Some(seg) = seg_end
                    .checked_sub(1)
                    .and_then(|idx| stack.lazy_shadows.get(idx))
                {
                    if seg.base_entry_len < depth_after {
                        break;
                    }
                    seg_end -= 1;
                    if seg.base_entry_len > depth_after {
                        continue;
                    }
                    let (_, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
                    for (class, _method, _bci) in extra.into_iter().rev() {
                        if cur_depth <= stop_depth {
                            break;
                        }
                        cur_depth -= 1;
                        let class_name = class.name();
                        if class_name == "java/security/AccessController"
                            || class_name.starts_with("jdk/internal/reflect/")
                            || class_name.starts_with("sun/reflect/")
                        {
                            continue;
                        }
                        result.classes.push(class);
                    }
                }
            }
            let _ = i;
            if cur_depth <= stop_depth {
                break;
            }
            cur_depth -= 1;

            let class = entry.frame.class();
            let class_name = class.name();
            let method_name = entry.frame.method().name();

            if class_name == "java/security/AccessController" {
                if method_name == "executePrivileged" {
                    result.is_privileged = true;
                    if let Some(state) = &entry.state {
                        if let Ok(Some(ctx)) = state.locals.get_object(1) {
                            result.privileged_context = Some(Value::Object(Some(ctx)));
                        }
                        if let Ok(Some(caller_mirror)) = state.locals.get_object(2) {
                            result.privileged_caller_mirror =
                                Some(Value::Object(Some(caller_mirror)));
                        }
                    }
                    return Ok(result);
                }
                continue;
            }
            if class_name.starts_with("jdk/internal/reflect/")
                || class_name.starts_with("sun/reflect/")
            {
                continue;
            }
            result.classes.push(class.clone());
        }

        if let Some(pf) = active_pf {
            result.is_privileged = true;
            result.privileged_context.clone_from(&pf.context);
            if let Some(caller) = &pf.caller_class {
                result.classes.push(caller.clone());
            }
        }

        Ok(result)
    }

    /// Get the current frame in the thread.
    ///
    /// # Errors
    ///
    /// if the current frame cannot be accessed.
    pub fn current_frame(&self) -> Result<Arc<Frame>> {
        self.stack.read().current_frame_materialized(&self.thread)
    }

    pub(crate) fn stack_overflow_reserve(&self) -> StackOverflowReserve<'_> {
        self.stack.write().overflow_reserve_depth += 1;
        StackOverflowReserve { thread: self }
    }

    /// Request asynchronous delivery of `throwable` on this thread (`Thread.stop0`).
    pub fn request_stop(&self, throwable: Value) {
        if let Ok(mut slot) = self.thread_control.pending_stop.lock() {
            *slot = Some(throwable);
        }
        self.thread_control
            .has_pending_stop
            .store(true, Ordering::Release);
        self.thread_control
            .suspended
            .store(false, Ordering::Release);
        self.thread_control.pending.store(true, Ordering::Release);
        self.thread_control.notify.notify_waiters();
        self.park_state.sleep_notify.notify_waiters();
        self.unpark();
    }

    /// Return `true` if a stop throwable is pending delivery on this thread.
    #[inline]
    pub fn has_pending_stop(&self) -> bool {
        self.thread_control.has_pending_stop.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn has_thread_control_event(&self) -> bool {
        self.thread_control.pending.load(Ordering::Relaxed)
    }

    fn take_pending_stop(&self) -> Option<Value> {
        if !self.has_pending_stop() {
            return None;
        }
        let taken = self
            .thread_control
            .pending_stop
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        self.thread_control
            .has_pending_stop
            .store(false, Ordering::Release);
        let still_pending = self.thread_control.suspended.load(Ordering::Acquire);
        self.thread_control
            .pending
            .store(still_pending, Ordering::Release);
        taken
    }

    /// Suspend execution of this thread until resumed (`Thread.suspend0`).
    pub fn suspend_thread(&self) {
        self.thread_control.suspended.store(true, Ordering::Release);
        self.thread_control.pending.store(true, Ordering::Release);
    }

    /// Resume execution of a suspended thread (`Thread.resume0`).
    pub fn resume_thread(&self) {
        self.thread_control
            .suspended
            .store(false, Ordering::Release);
        let still_pending = self.thread_control.has_pending_stop.load(Ordering::Acquire);
        self.thread_control
            .pending
            .store(still_pending, Ordering::Release);
        self.thread_control.notify.notify_waiters();
    }

    /// Wait while suspended and deliver any pending asynchronous stop throwable.
    ///
    /// # Errors
    /// Returns `Error::Throwable` when a pending `Thread.stop0` throwable is delivered.
    pub async fn poll_thread_control(&self) -> Result<()> {
        loop {
            if let Some(throwable) = self.take_pending_stop() {
                return Err(crate::Error::Throwable(throwable));
            }
            if !self.thread_control.suspended.load(Ordering::Acquire) {
                break;
            }
            let notified = self.thread_control.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.has_pending_stop() || !self.thread_control.suspended.load(Ordering::Acquire) {
                continue;
            }
            notified.await;
        }
        if let Some(throwable) = self.take_pending_stop() {
            return Err(crate::Error::Throwable(throwable));
        }
        Ok(())
    }

    /// Set the thread as interrupted.
    pub fn interrupt(&self) {
        self.park_state.interrupted.store(true, Ordering::SeqCst);
        self.park_state.sleep_notify.notify_waiters();
        self.park_state.notify.notify_waiters();
        #[cfg(target_family = "wasm")]
        crate::fast_jit::wasm_rt::note_peer_woken();
    }

    /// Check if the thread is interrupted and clear the interrupt if specified.
    pub fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        if clear_interrupt {
            self.park_state.interrupted.swap(false, Ordering::SeqCst)
        } else {
            self.park_state.interrupted.load(Ordering::SeqCst)
        }
    }

    /// Sleep the thread for the specified duration.  The sleep is interruptible; if another
    /// thread calls `interrupt()`, this method will return `true` to indicate the thread was
    /// interrupted, clearing the interrupt flag.
    ///
    /// # Arguments
    ///
    /// * `duration` - The duration to sleep.
    ///
    /// # Returns
    ///
    /// Returns `true` if the sleep was interrupted, `false` if it completed normally.
    pub async fn sleep(&self, duration: Duration) -> bool {
        // Check if already interrupted; return immediately if so
        if self.is_interrupted(true) {
            return true;
        }
        if self.has_pending_stop() {
            return false;
        }

        if duration.is_zero() {
            return false;
        }

        let deadline = Instant::now() + duration;
        #[cfg(target_family = "wasm")]
        let _coop_timer = crate::fast_jit::wasm_rt::CoopTimerGuard::register(
            deadline.into_std(),
            Arc::clone(&self.park_state.sleep_notify),
        );
        #[cfg(not(target_family = "wasm"))]
        let mut hrtimer = if duration <= native_hrtimer::MAX_HRTIMER_DURATION {
            native_hrtimer::schedule(deadline.into_std())
        } else {
            None
        };
        loop {
            // Register waiter before re-checking interrupt/stop flags to avoid lost wakeups.
            let notified = self.park_state.sleep_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.is_interrupted(true) {
                return true;
            }
            if self.has_pending_stop() {
                return false;
            }
            if Instant::now() >= deadline {
                return false;
            }

            #[cfg(not(target_family = "wasm"))]
            if let Some(timer_notify) = hrtimer.as_ref().map(|(n, _)| Arc::clone(n)) {
                tokio::select! {
                    biased;

                    () = timer_notify.notified() => {
                        if Instant::now() >= deadline {
                            return false;
                        }
                        // Wall-clock `hrtimer` elapsed before Tokio's clock reached `deadline`
                        // (e.g. under `tokio::time::pause()`): drop `hrtimer` and fall back to
                        // `tokio::time::sleep_until` instead of parking forever on a spent notify.
                        hrtimer = None;
                    }
                    () = notified => {
                        if self.has_pending_stop() {
                            return false;
                        }
                        if self.is_interrupted(true) {
                            return true;
                        }
                    }
                }
                continue;
            }

            tokio::select! {
                biased;  // Prefer checking sleep completion first

                () = tokio::time::sleep_until(deadline) => {
                    // Sleep completed normally
                    #[cfg(target_family = "wasm")]
                    crate::fast_jit::wasm_rt::note_thread_active(self.id);
                    return false;
                }
                () = notified => {
                    // Woken by interrupt or async stop; ignore any spurious wakeups.
                    #[cfg(target_family = "wasm")]
                    crate::fast_jit::wasm_rt::note_thread_active(self.id);
                    if self.has_pending_stop() {
                        return false;
                    }
                    if self.is_interrupted(true) {
                        return true;
                    }
                }
            }
        }
    }

    async fn park_until(&self, duration: Duration, deadline: Instant) {
        if duration.is_zero() {
            return;
        }
        #[cfg(target_family = "wasm")]
        let _coop_timer = crate::fast_jit::wasm_rt::CoopTimerGuard::register(
            deadline.into_std(),
            Arc::clone(&self.park_state.notify),
        );

        let notified = self.park_state.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        #[cfg(not(target_family = "wasm"))]
        let _parked_guard = ParkedFlagGuard::enter(&self.park_state.parked);
        if !self.is_interrupted(false)
            && !self.has_pending_stop()
            && !self.park_state.permit.swap(false, Ordering::SeqCst)
        {
            #[cfg(not(target_family = "wasm"))]
            let hrtimer = if duration <= native_hrtimer::MAX_HRTIMER_DURATION {
                native_hrtimer::schedule(deadline.into_std())
            } else {
                None
            };
            #[cfg(not(target_family = "wasm"))]
            if let Some((timer_notify, _cancel)) = hrtimer {
                tokio::select! {
                    biased;
                    () = notified => {}
                    () = timer_notify.notified() => {}
                }
            } else {
                let _ = timeout_at(deadline, notified).await;
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = duration;
                let _ = timeout_at(deadline, notified).await;
                crate::fast_jit::wasm_rt::note_thread_active(self.id);
            }
            self.park_state.permit.swap(false, Ordering::Acquire);
        }
    }

    /// Park the thread.  If the permit is available, it will be consumed and the thread will return
    /// immediately. If the permit is not available, the thread will be parked until it is unparked
    /// or the specified time has elapsed.
    ///
    /// # Arguments
    ///
    /// * `is_absolute` - If true, the `time` parameter is treated as an absolute timestamp
    ///   (milliseconds since epoch).
    /// * `time` - The time to park the thread. If `is_absolute` is true, this is the absolute
    ///   timestamp in milliseconds since epoch. If `is_absolute` is false, this is the relative
    ///   duration in nanoseconds.
    ///
    /// # Errors
    ///
    /// If the parking operation fails, an error will be returned.
    pub async fn park(&self, is_absolute: bool, time: u64) -> Result<()> {
        if self.is_interrupted(false) || self.has_pending_stop() {
            return Ok(());
        }

        // Fast-path: if permit is available, consume it and return
        if self.park_state.permit.swap(false, Ordering::Acquire) {
            return Ok(());
        }

        // Calculate target time or duration
        if time == 0 {
            // Infinite park: register before rechecking permit/interrupt to avoid lost wakeups.
            loop {
                if self.is_interrupted(false)
                    || self.has_pending_stop()
                    || self.park_state.permit.swap(false, Ordering::Acquire)
                {
                    break;
                }
                let notified = self.park_state.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                #[cfg(not(target_family = "wasm"))]
                let _parked_guard = ParkedFlagGuard::enter(&self.park_state.parked);
                if self.is_interrupted(false)
                    || self.has_pending_stop()
                    || self.park_state.permit.swap(false, Ordering::SeqCst)
                {
                    break;
                }
                notified.await;
                #[cfg(target_family = "wasm")]
                crate::fast_jit::wasm_rt::note_thread_active(self.id);
            }
        } else if is_absolute {
            // Absolute timestamp (milliseconds since epoch)
            let now = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|error| RuntimeException(format!("Time went backwards: {error}")))?
                    .as_millis(),
            )?;
            let duration = Duration::from_millis(time.saturating_sub(now));
            self.park_until(duration, Instant::now() + duration).await;
        } else {
            // Relative duration in nanoseconds
            let duration = Duration::from_nanos(time);
            self.park_until(duration, Instant::now() + duration).await;
        }
        Ok(())
    }

    /// Unpark the thread if it is parked.
    pub fn unpark(&self) {
        let was_permitted = self.park_state.permit.swap(true, Ordering::SeqCst);
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = was_permitted;
            #[cfg(any(
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
            if self.park_state.parked.load(Ordering::SeqCst)
                && native_hrtimer::wake_off_worker(Arc::clone(&self.park_state.notify))
            {
                return;
            }
            self.park_state.notify.notify_one();
        }
        #[cfg(target_family = "wasm")]
        {
            self.park_state.notify.notify_one();
            if was_permitted {
                crate::fast_jit::wasm_rt::note_peer_woken();
            } else {
                crate::fast_jit::wasm_rt::note_peer_unparked(self.id);
            }
        }
    }

    /// Interrupt and wake a thread during VM shutdown or task cancellation without signaling
    /// the Wasm cooperative scheduler that a live peer thread was unparked.
    pub(crate) fn wake_for_shutdown(&self) {
        self.park_state.interrupted.store(true, Ordering::SeqCst);
        self.park_state.permit.store(true, Ordering::SeqCst);
        self.park_state.sleep_notify.notify_waiters();
        self.park_state.notify.notify_waiters();
    }

    /// Print the stack trace. Used for debugging.
    #[expect(
        clippy::print_stderr,
        reason = "diagnostic stack trace printer writes to stderr"
    )]
    pub(crate) async fn print_stack_trace(&self) {
        let name = self.name().await;
        eprintln!("Thread: {name}");
        let frames = self.stack.read().frames_materialized(&self.thread);
        for frame in frames.iter().rev() {
            let class = frame.class();
            let class_name = class.name();
            let mut source = class.source_file().unwrap_or_default().to_string();
            let method = frame.method();
            let method_name = method.name();
            let program_counter = frame.program_counter();
            let line_number = method.line_number(program_counter);
            if line_number > 0 {
                if source.is_empty() {
                    source = line_number.to_string();
                } else {
                    source = format!("{source}:{line_number}");
                }
            }
            if source.is_empty() {
                eprintln!("    at {class_name}.{method_name}");
            } else {
                eprintln!("    at {class_name}.{method_name}({source})");
            }
        }
    }
}

impl ristretto_types::Thread for Thread {
    type Vm = VM;
    type Frame = Frame;

    fn id(&self) -> u64 {
        self.id
    }

    fn logical_thread_id(&self) -> u64 {
        Self::logical_thread_id(self)
    }

    fn vm(&self) -> Result<Arc<VM>> {
        Self::vm(self)
    }

    fn finalization_enabled(&self) -> bool {
        self.finalization_enabled
    }

    fn monitor_registry(&self) -> Option<&ristretto_types::monitor::MonitorRegistry> {
        self.monitor_registry.as_deref()
    }

    fn vm_metrics(&self) -> Option<&ristretto_types::VmMetrics> {
        self.vm_metrics.as_deref()
    }

    fn vm_exit_state(&self) -> Option<&ristretto_types::VmExitState> {
        self.vm_exit_state.as_deref()
    }

    fn set_carrier_thread_status_fast(&self, status_bits: i32) -> bool {
        let Ok(guard) = self.carrier_object.try_read() else {
            return false;
        };
        let Value::Object(Some(gc_obj)) = &*guard else {
            return false;
        };
        let borrowed = ristretto_classloader::BorrowedObject::from_gc_object(gc_obj);
        if let Some(Some(holder)) = borrowed.field_object_fast("holder")
            && holder
                .set_field_i32_fast("threadStatus", status_bits)
                .is_some()
        {
            return true;
        }
        borrowed
            .set_field_i32_fast("threadStatus", status_bits)
            .is_some()
    }

    fn needs_thread_control_poll(&self) -> bool {
        self.has_pending_stop() || self.thread_control.suspended.load(Ordering::Acquire)
    }

    fn name(&self) -> ristretto_types::BoxFuture<'_, String> {
        Box::pin(async move { Self::name(self).await })
    }

    fn set_name<'a>(&'a self, name: &'a str) -> ristretto_types::BoxFuture<'a, ()> {
        Box::pin(async move { Self::set_name(self, name).await })
    }

    fn java_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        Self::java_object_fast_return(self)
    }

    fn java_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::java_object(self).await })
    }

    fn set_java_object(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_java_object(self, value).await })
    }

    fn carrier_object_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        Self::carrier_object_fast_return(self)
    }

    fn carrier_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::carrier_object(self).await })
    }

    fn set_current_thread(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_current_thread(self, value).await })
    }

    fn scoped_value_cache_fast_return(&self) -> Option<ristretto_classloader::BorrowedReturn> {
        Self::scoped_value_cache_fast_return(self)
    }

    fn scoped_value_cache(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::scoped_value_cache(self).await })
    }

    fn set_scoped_value_cache(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_scoped_value_cache(self, value).await })
    }

    fn find_scoped_value_bindings(&self) -> ristretto_types::BoxFuture<'_, Result<Value>> {
        Box::pin(std::future::ready(Self::find_scoped_value_bindings(self)))
    }

    fn continuation_enter_special(
        &self,
        continuation: Value,
        is_continue: bool,
        is_virtual_thread: bool,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            Self::continuation_enter_special(self, continuation, is_continue, is_virtual_thread)
                .await
        })
    }

    fn continuation_do_yield(&self) -> Result<i32> {
        Self::continuation_do_yield(self)
    }

    fn continuation_pin(&self) -> Result<()> {
        Self::continuation_pin(self)
    }

    fn continuation_unpin(&self) -> Result<()> {
        Self::continuation_unpin(self)
    }

    fn continuation_is_pinned(&self, scope: &Value) -> i32 {
        Self::continuation_is_pinned(self, scope)
    }

    fn continuation_frames(
        &self,
        continuation: &Value,
    ) -> ristretto_types::BoxFuture<'_, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Self::continuation_frames(
            self,
            continuation,
        )))
    }

    fn frames_for_current_continuation<'a>(
        &'a self,
        scope: Option<&'a Value>,
    ) -> ristretto_types::BoxFuture<'a, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Ok(
            Self::frames_for_current_continuation(self, scope),
        )))
    }

    fn capture_backtrace_frames_sync(&self) -> Option<Vec<(Arc<Class>, Arc<Method>, usize)>> {
        Self::capture_backtrace_frames_sync(self)
    }

    fn try_unmount_for_wait(
        &self,
        monitor: Arc<ristretto_types::monitor::Monitor>,
        millis: i64,
    ) -> ristretto_types::BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Self::try_unmount_for_wait(self, monitor, millis).await })
    }

    fn frames(&self) -> ristretto_types::BoxFuture<'_, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Self::frames(self)))
    }

    fn access_control_stack(&self) -> Result<ristretto_types::AccessControlStack> {
        Self::access_control_stack(self)
    }

    fn push_privileged_frame(
        &self,
        caller_class: Option<Arc<Class>>,
        context: Option<Value>,
    ) -> usize {
        Self::push_privileged_frame(self, caller_class, context)
    }

    fn pop_privileged_frame(&self, token: usize) {
        Self::pop_privileged_frame(self, token);
    }

    fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        Self::innermost_privileged_frame_depth(self)
    }

    fn interrupt(&self) {
        Self::interrupt(self);
    }

    fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        Self::is_interrupted(self, clear_interrupt)
    }

    fn interrupt_notify(&self) -> Option<&tokio::sync::Notify> {
        Some(&self.park_state.sleep_notify)
    }

    fn sleep(&self, duration: Duration) -> ristretto_types::BoxFuture<'_, bool> {
        Box::pin(async move { Self::sleep(self, duration).await })
    }

    fn park(&self, is_absolute: bool, time: u64) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::park(self, is_absolute, time).await })
    }

    fn unpark(&self) {
        Self::unpark(self);
    }

    fn request_stop(&self, throwable: Value) {
        Self::request_stop(self, throwable);
    }

    fn has_pending_stop(&self) -> bool {
        Self::has_pending_stop(self)
    }

    fn suspend_thread(&self) {
        Self::suspend_thread(self);
    }

    fn resume_thread(&self) {
        Self::resume_thread(self);
    }

    fn poll_thread_control(&self) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::poll_thread_control(self).await })
    }

    fn class<'a>(
        &'a self,
        class_name: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::class(self, class_name).await })
    }

    fn class_java_str<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::class_java_str(self, class_name).await })
    }

    fn load_and_link_class<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::load_and_link_class(self, class_name).await })
    }

    fn register_class(&self, class: Arc<Class>) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::register_class(self, class).await })
    }

    fn load_referenced_class<'a>(
        &'a self,
        caller: &'a Arc<Class>,
        name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::load_referenced_class(self, caller, name).await })
    }

    fn resolve_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
        initialize: bool,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move {
            let class = self.link_class(class.clone()).await?;
            if initialize {
                self.initialize_class(&class).await?;
            }
            Ok(class)
        })
    }

    fn verify_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
    ) -> ristretto_types::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let vm = self.vm()?;
            self.verify_class_if_needed(&vm, class).await
        })
    }

    fn invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Self::invoke(self, class, method, parameters).await })
    }

    fn try_invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::try_invoke(self, class, method, parameters).await })
    }

    fn execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Self::execute(self, class, method, parameters).await })
    }

    fn try_execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::try_execute(self, class, method, parameters).await })
    }

    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::object(self, class_name, descriptor, parameters).await })
    }

    fn intern_string<'a>(
        &'a self,
        string: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let vm = Self::vm(self)?;
            vm.string_pool().intern(self, string).await
        })
    }

    fn transform_class_file_bytes<'a>(
        &'a self,
        request: ristretto_types::ClassTransformRequest<'a>,
    ) -> ristretto_types::BoxFuture<'a, Result<(Vec<u8>, Vec<u8>)>> {
        Box::pin(async move { Self::transform_class_file_bytes(self, request).await })
    }

    fn redefine_classes(
        &self,
        agent_handle: i64,
        definitions: Vec<(Arc<Class>, Vec<u8>)>,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::redefine_classes(self, agent_handle, definitions).await })
    }

    fn retransform_classes(
        &self,
        agent_handle: i64,
        classes: Vec<Arc<Class>>,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::retransform_classes(self, agent_handle, classes).await })
    }

    fn load_agent<'a>(
        &'a self,
        jar_path: &'a str,
        options: Option<&'a str>,
        is_dynamic: bool,
    ) -> ristretto_types::BoxFuture<'a, Result<()>> {
        Box::pin(async move { Self::load_agent(self, jar_path, options, is_dynamic).await })
    }

    fn invalidate_method_caches(&self) -> Result<()> {
        self.vm()?.invalidate_method_caches();
        Ok(())
    }

    fn detach_gc_scope(&self, f: &mut dyn FnMut()) {
        if let Some(gc_ctx) = &self.gc_context {
            gc_ctx.detach_while(f);
        } else {
            f();
        }
    }

    fn metrics(&self) -> &ristretto_types::ThreadMetrics {
        &self.metrics
    }

    fn allocated_bytes(&self) -> u64 {
        self.gc_context
            .as_ref()
            .map_or(0, ristretto_gc::ExecutionContext::allocated_bytes)
    }

    fn held_monitors(&self) -> Vec<(i64, Value, i32)> {
        let mut result = Vec::new();
        {
            let stack = self.stack.read();
            let total = stack.materialized_frame_count();
            #[cfg(all(
                not(target_family = "wasm"),
                any(
                    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
            ))]
            let (mut extra_shadow_frames, mut seg_idx) = (0usize, 0usize);
            for (idx, entry) in stack.entries.iter().enumerate() {
                #[cfg(all(
                    not(target_family = "wasm"),
                    any(
                        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
                ))]
                let depth_from_bottom = idx + extra_shadow_frames;
                #[cfg(not(all(
                    not(target_family = "wasm"),
                    any(
                        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
                )))]
                let depth_from_bottom = idx;
                if let Some((monitor_id, obj)) = entry.monitor.monitor_info() {
                    let depth =
                        i32::try_from(total.saturating_sub(1).saturating_sub(depth_from_bottom))
                            .unwrap_or(-1);
                    result.push((monitor_id, obj, depth));
                }
                #[cfg(all(
                    not(target_family = "wasm"),
                    any(
                        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
                ))]
                {
                    let depth_after = idx + 1;
                    while let Some(seg) = stack.lazy_shadows.get(seg_idx) {
                        if seg.base_entry_len < depth_after {
                            seg_idx += 1;
                            continue;
                        }
                        if seg.base_entry_len > depth_after {
                            break;
                        }
                        seg_idx += 1;
                        let (_, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
                        extra_shadow_frames += extra.len();
                    }
                }
            }
        }
        let gc = self.vm().ok().map(|vm| vm.garbage_collector().clone());
        result.extend(self.explicit_monitors.snapshot_held(gc.as_ref()));
        result
    }
}

#[cfg(test)]
mod thread_coverage_tests {
    use super::*;
    use ristretto_classfile::JavaStr;
    use ristretto_types::Thread as _;

    #[expect(
        clippy::too_many_lines,
        reason = "exercises thread control, sleep/park, monitors, JVMTI MethodEntry/Exit, and linkage errors"
    )]
    #[tokio::test]
    async fn test_thread_control_sleep_park_monitors_and_helpers() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // 1. Thread stop / suspend / resume / poll_thread_control
        let stop_ex = thread
            .object("java/lang/Error", "", &[] as &[Value])
            .await?;
        thread.request_stop(stop_ex.clone());
        assert!(thread.has_pending_stop());
        assert!(thread.has_thread_control_event());
        assert!(!thread.sleep(Duration::from_millis(5)).await);
        assert!(matches!(
            thread.poll_thread_control().await,
            Err(crate::Error::Throwable(_))
        ));
        assert!(!thread.has_pending_stop());
        assert!(thread.take_pending_stop().is_none());

        // Suspend and resume across a spawned task
        thread.suspend_thread();
        let t_clone = thread.clone();
        let resumer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            t_clone.resume_thread();
        });
        thread.poll_thread_control().await?;
        let _ = resumer.await;

        // 2. Sleep: already interrupted, zero duration, normal short sleep, and interrupted mid-sleep
        thread.interrupt();
        assert!(thread.sleep(Duration::from_millis(50)).await);
        assert!(!thread.sleep(Duration::ZERO).await);
        assert!(!thread.sleep(Duration::from_millis(2)).await);
        let t_int = thread.clone();
        let interrupter = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            t_int.interrupt();
        });
        assert!(thread.sleep(Duration::from_millis(500)).await);
        let _ = interrupter.await;

        // 3. Park / park_until / unpark
        thread.unpark();
        thread.park(false, 0).await?;
        thread.park(false, 2_000_000).await?;
        let d = Duration::from_millis(3);
        thread.park_until(d, Instant::now() + d).await;
        thread.park_until(Duration::ZERO, Instant::now()).await;

        // 4. print_stack_trace
        thread.print_stack_trace().await;

        // 5. set_current_thread, scoped_value_cache_fast_return, find_scoped_value_bindings,
        //    innermost_privileged_frame_depth, access_control_stack, class_java_str, held_monitors
        let carrier = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        thread.set_java_object(carrier.clone()).await;
        thread.set_current_thread(carrier.clone()).await;
        thread.set_current_thread(Value::Object(None)).await;
        let _ = thread.scoped_value_cache_fast_return();
        thread.set_scoped_value_cache(carrier.clone()).await;
        assert!(thread.scoped_value_cache_fast_return().is_some());
        thread.set_scoped_value_cache(Value::Object(None)).await;
        let _ = thread.find_scoped_value_bindings().await;
        assert!(thread.innermost_privileged_frame_depth().is_none());
        let _ = thread.access_control_stack()?;
        let obj_cls = thread
            .class_java_str(JavaStr::try_from_str("java/lang/Object")?)
            .await?;
        assert_eq!(obj_cls.name(), "java/lang/Object");

        // held_monitors with an explicit monitor held
        if let Value::Object(Some(gc_obj)) = &carrier {
            thread.enter_monitor(gc_obj).await?;
            assert_eq!(thread.held_monitors().len(), 1);
            thread.exit_monitor(gc_obj)?;
        }

        // Push a real frame + unloadable class frame to cover `print_stack_trace` (non-empty),
        // `visit_unloadable_frame_class`, `find_scoped_value_bindings`, and `held_monitors` (sync frame).
        #[cfg(not(target_family = "wasm"))]
        {
            use ristretto_classfile::{
                ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, MethodAccessFlags,
                attributes::{Attribute, Instruction},
            };
            use ristretto_classloader::{ClassLoader, ClassPath};
            let custom_loader = ClassLoader::new_custom("thread-cov", ClassPath::new(Vec::new()));
            let _ = crate::JavaObject::to_object(&custom_loader, &thread).await?;
            let mut cp = ConstantPool::default();
            let this_c = cp.add_class("java/lang/ScopedValue$Carrier")?;
            let super_c = cp.add_class("java/lang/Object")?;
            let mn = cp.add_utf8("runWith")?;
            let md = cp.add_utf8("()V")?;
            let ci = cp.add_utf8("Code")?;
            let sc_cls = Class::from(
                Some(Arc::downgrade(&custom_loader)),
                ClassFile {
                    version: JAVA_21,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: cp,
                    this_class: this_c,
                    super_class: super_c,
                    methods: vec![ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
                        name_index: mn,
                        descriptor_index: md,
                        attributes: vec![Attribute::Code {
                            name_index: ci,
                            max_stack: 2,
                            max_locals: 2,
                            code: vec![Instruction::Return],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            let _ = crate::JavaObject::to_object(&sc_cls, &thread).await?;
            let sc_m = sc_cls.try_get_method("runWith", "()V")?;
            {
                let mut stack = thread.stack_for_test().write();
                let frame = stack.take_frame(thread.weak_self(), &sc_cls, &sc_m);
                let mut state = stack.take_state();
                state.locals.reset([carrier.clone()], 2);
                stack.push_materialized_reg_frame(frame, state, 0, true);
                if let Some(entry) = stack.entries.last_mut()
                    && let Value::Object(Some(gc_obj)) = &carrier
                {
                    let mon_id = ristretto_intrinsics::get_monitor_id(gc_obj).expect("mon id");
                    let mon = vm.monitor_registry().monitor(mon_id);
                    let _ = mon.try_acquire(thread.logical_thread_id());
                    entry.monitor = MonitorGuard::held(
                        mon_id,
                        mon,
                        thread.logical_thread_id(),
                        carrier.clone(),
                    );
                }
            }
            thread.print_stack_trace().await;
            let mut visited = 0usize;
            Thread::visit_unloadable_frame_class(&sc_cls, &mut |_| visited += 1);
            assert!(visited >= 2);
            let _ = thread.find_scoped_value_bindings().await;
            assert_eq!(thread.held_monitors().len(), 1);
            // Clearing entries drops `MethodMonitor` with `released == false` -> covers `MethodMonitor::drop`!
            thread.stack_for_test().write().entries.clear();
            let _ = custom_loader;
        }

        // Execute a real Java method while JVMTI MethodEntry + MethodExit are enabled
        // (covers `thread/execution.rs` debug_active MethodEntry/MethodExit & sync interpreter paths!).
        {
            use crate::JavaObject as _;
            let jvmti_env =
                crate::jvmti::JvmtiEnv::new(Arc::downgrade(&vm), Arc::clone(vm.jvmti_manager()));
            let _ = jvmti_env.set_event_notification_mode(
                true,
                crate::jvmti::JvmtiEvent::MethodEntry,
                None,
            );
            let _ = jvmti_env.set_event_notification_mode(
                true,
                crate::jvmti::JvmtiEvent::MethodExit,
                None,
            );
            let s = "hello".to_object(&thread).await?;
            let res = thread
                .invoke("java.lang.String", "length()I", std::slice::from_ref(&s))
                .await?;
            assert_eq!(res, Some(Value::Int(5)));
            jvmti_env.dispose();
        }

        // Class-loading linkage error paths: preview version rejected, self-superclass circularity,
        // self-interface circularity, and `<clinit>` throw -> ExceptionInInitializerError!
        {
            use ristretto_classfile::{
                ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, JAVA_PREVIEW_MINOR_VERSION,
                MethodAccessFlags, Version,
                attributes::{Attribute, Instruction},
            };
            let mut cp_prev = ConstantPool::default();
            let tc_prev = cp_prev.add_class("PreviewRejected")?;
            let sc_prev = cp_prev.add_class("java/lang/Object")?;
            let cls_prev = Class::from(
                None,
                ClassFile {
                    version: Version::Java21 {
                        minor: JAVA_PREVIEW_MINOR_VERSION,
                    },
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: cp_prev,
                    this_class: tc_prev,
                    super_class: sc_prev,
                    ..Default::default()
                },
            )?;
            assert!(thread.resolve_class(&cls_prev, false).await.is_err());

            let mut cp_sup = ConstantPool::default();
            let tc_sup = cp_sup.add_class("SelfSuperCircular")?;
            let cls_sup = Class::from(
                None,
                ClassFile {
                    version: JAVA_21,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: cp_sup,
                    this_class: tc_sup,
                    super_class: tc_sup,
                    ..Default::default()
                },
            )?;
            assert!(thread.resolve_class(&cls_sup, false).await.is_err());

            let mut cp_if = ConstantPool::default();
            let tc_if = cp_if.add_class("SelfIfaceCircular")?;
            let sc_if = cp_if.add_class("java/lang/Object")?;
            let cls_if = Class::from(
                None,
                ClassFile {
                    version: JAVA_21,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    constant_pool: cp_if,
                    this_class: tc_if,
                    super_class: sc_if,
                    interfaces: vec![tc_if],
                    ..Default::default()
                },
            )?;
            assert!(thread.resolve_class(&cls_if, false).await.is_err());

            // Class whose `<clinit>` throws NullPointerException -> ExceptionInInitializerError!
            let mut cp_init = ConstantPool::default();
            let tc_init = cp_init.add_class("FailingClinitCls")?;
            let sc_init = cp_init.add_class("java/lang/Object")?;
            let mn = cp_init.add_utf8("<clinit>")?;
            let md = cp_init.add_utf8("()V")?;
            let ci = cp_init.add_utf8("Code")?;
            let cls_init = Class::from(
                None,
                ClassFile {
                    version: JAVA_21,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: cp_init,
                    this_class: tc_init,
                    super_class: sc_init,
                    methods: vec![ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::STATIC,
                        name_index: mn,
                        descriptor_index: md,
                        attributes: vec![Attribute::Code {
                            name_index: ci,
                            max_stack: 2,
                            max_locals: 0,
                            code: vec![Instruction::Aconst_null, Instruction::Athrow],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            let _ = thread.resolve_class(&cls_init, false).await;
            assert!(thread.initialize_class(&cls_init).await.is_err());
        }

        // Thread trait methods: redefine_classes / retransform_classes / load_agent / continuation_frames
        let _ =
            ristretto_types::Thread::continuation_frames(&*thread, &Value::Object(None)).await?;
        let _ = ristretto_types::Thread::redefine_classes(&*thread, 0, Vec::new()).await;
        let _ = ristretto_types::Thread::retransform_classes(&*thread, 0, Vec::new()).await;
        let _ =
            ristretto_types::Thread::load_agent(&*thread, "/nonexistent/agent.jar", None, false)
                .await;
        let _ = vm;
        Ok(())
    }
}
