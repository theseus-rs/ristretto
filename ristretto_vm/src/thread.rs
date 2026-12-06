use crate::Error::{InternalError, UnsupportedClassFileVersion};
use crate::IntrinsicMethod;
use crate::JavaError::{
    RuntimeException, StackOverflowError, UnsatisfiedLinkError, UnsupportedClassVersionError,
    VerifyError,
};
use crate::RustValue;
use crate::configuration::{DEFAULT_MAX_JAVA_STACK_SIZE, JAVA_STACK_SLOT_SIZE, VerifyMode};
use crate::frame::{
    BatchExit, CallParameters, ExecutionResult, FrameState, INSTRUCTION_BATCH_SIZE, MethodCall,
};
use crate::java_object::JavaObject;
use crate::rust_value::process_values;
use crate::{Frame, Result, VM};

use portable_atomic::AtomicU64;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::verifiers::bytecode::{VerifierConfig, verify_class};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, FieldType,
    JAVA_PREVIEW_MINOR_VERSION, JavaStr, JavaString, MethodAccessFlags,
};
use ristretto_classloader::{Class, ClassLoaderType, Method, Object, Value};
use ristretto_intrinsics::get_monitor_id;
use ristretto_macros::async_method;
use ristretto_types::method_resolution;
use ristretto_types::native_memory::ScopedAccess;
use ristretto_types::{Assignable, VM as _};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{Notify, RwLock};
use tokio::time::{Instant, timeout_at};
use tracing::{Level, debug, event_enabled};

#[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
// Leave headroom for Java StackOverflowError construction and unwinding before hitting the
// Rust native stack guard page.
const NATIVE_STACK_RED_ZONE: usize = 512 * 1024;

#[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
// Tighter native stack red zone allowed while constructing/unwinding a StackOverflowError.
const NATIVE_STACK_RESERVE_RED_ZONE: usize = 128 * 1024;

#[path = "continuation.rs"]
mod continuation;
use continuation::MountedContinuation;
pub(crate) use continuation::clear_registry as clear_continuations;

#[path = "explicit_monitors.rs"]
mod explicit_monitors;
use explicit_monitors::ExplicitMonitors;

#[path = "instrumentation.rs"]
mod instrumentation;

const STACK_OVERFLOW_RESERVE_SLOTS: usize = 1_024;

/// Maximum nested native-to-Java `Thread::execute` re-entries allowed outside compiled frames.
///
/// Bounds recursive reflective/method-handle chains (JVMS §2.5.6) consistently across OS thread
/// stack sizes while leaving ample headroom for deep reflection/DI graphs such as Spring Boot.
const MAX_NATIVE_REENTRY_DEPTH: usize = 512;

/// Additional native re-entry depth reserved while constructing and unwinding `StackOverflowError`.
const NATIVE_REENTRY_RESERVE_DEPTH: usize = 64;

/// Number of bytecodes to dispatch before yielding to the Tokio runtime.
const INSTRUCTION_YIELD_COUNT: u32 = 4096;

/// A cancelled initializer cannot leave other logical threads waiting forever,
/// or allow its partial side effects to replay on a later initialization attempt.
struct ClassInitializationGuard<'a> {
    class: &'a Class,
    thread_id: u64,
}

impl Drop for ClassInitializationGuard<'_> {
    fn drop(&mut self) {
        if matches!(self.class.initialization_state(),
            Ok(ristretto_classloader::InitializationState::BeingInitialized { thread_id })
                if thread_id == self.thread_id)
        {
            let _ = self
                .class
                .fail_initialization("Class initialization cancelled".to_owned());
        }
    }
}

struct RuntimeVerificationContext<'a> {
    class: &'a Arc<Class>,
    resolved: &'a HashMap<String, Arc<Class>>,
    attempted: &'a HashSet<String>,
    missing: RefCell<Vec<JavaString>>,
}

impl RuntimeVerificationContext<'_> {
    fn is_attempted(&self, name: &JavaStr) -> bool {
        if name == self.class.java_name() {
            return true;
        }
        let name_str = name.to_str_lossy();
        self.attempted.contains(name_str.as_ref())
    }

    fn lookup(&self, name: &JavaStr) -> Option<&Arc<Class>> {
        if name == self.class.java_name() {
            return Some(self.class);
        }
        let name_str = name.to_str_lossy();
        if let Some(cls) = self.resolved.get(name_str.as_ref()) {
            return Some(cls);
        }
        if !name.as_bytes().starts_with(b"[") && !self.attempted.contains(name_str.as_ref()) {
            self.missing.borrow_mut().push(name.to_owned());
        }
        None
    }

    fn is_class_subclass(sub: &Arc<Class>, sup: &JavaStr) -> bool {
        if sub.java_name() == sup || sup.as_bytes() == b"java/lang/Object" {
            return true;
        }
        let mut current = sub.parent().ok().flatten();
        while let Some(parent) = current {
            if parent.java_name() == sup {
                return true;
            }
            current = parent.parent().ok().flatten();
        }
        false
    }

    fn has_cross_package_protected_super_member(&self, access: &MemberAccess<'_>) -> bool {
        let name = access.name.to_str_lossy();
        let descriptor = access.descriptor.to_str_lossy();
        let is_field = matches!(
            access.instruction,
            Instruction::Getfield(_) | Instruction::Putfield(_)
        );
        let mut current = self.class.parent().ok().flatten();
        while let Some(cls) = current {
            let is_protected = if is_field {
                cls.declared_field(name.as_ref())
                    .is_ok_and(|field| field.access_flags().contains(FieldAccessFlags::PROTECTED))
            } else {
                cls.method(name.as_ref(), descriptor.as_ref())
                    .is_some_and(|method| {
                        method.access_flags().contains(MethodAccessFlags::PROTECTED)
                    })
            };
            if is_protected && !self.class.same_runtime_package(&cls).unwrap_or(true) {
                return true;
            }
            current = cls.parent().ok().flatten();
        }
        false
    }

    fn find_protected_declarer(&self, access: &MemberAccess<'_>) -> Option<Arc<Class>> {
        let owner_cls = self.lookup(access.owner)?;
        let name = access.name.to_str_lossy();
        let descriptor = access.descriptor.to_str_lossy();
        let is_field = matches!(
            access.instruction,
            Instruction::Getfield(_) | Instruction::Putfield(_)
        );
        let mut current = Some(owner_cls.clone());
        while let Some(cls) = current {
            if is_field {
                if let Ok(field) = cls.declared_field(name.as_ref()) {
                    if field.access_flags().contains(FieldAccessFlags::PROTECTED) {
                        return Some(cls);
                    }
                    return None;
                }
            } else if let Some(method) = cls.method(name.as_ref(), descriptor.as_ref()) {
                if method.access_flags().contains(MethodAccessFlags::PROTECTED) {
                    return Some(cls);
                }
                return None;
            }
            current = cls.parent().ok().flatten();
        }
        None
    }
}

fn descriptor_to_internal_name(desc: &JavaStr) -> Option<JavaString> {
    let bytes = desc.as_bytes();
    if bytes.starts_with(b"L") && bytes.ends_with(b";") && bytes.len() >= 2 {
        let inner = bytes.get(1..bytes.len().saturating_sub(1))?;
        return JavaString::from_mutf8(inner.to_vec()).ok();
    }
    Some(desc.to_owned())
}

impl VerificationContext for RuntimeVerificationContext<'_> {
    fn verify_member_access(
        &self,
        access: &MemberAccess<'_>,
    ) -> ristretto_classfile::verifiers::error::Result<()> {
        // JVMS §4.10.1.8: for a protected instance member declared in a superclass in a
        // different run-time package, the receiver type must be assignable to current_class.
        if !matches!(
            access.instruction,
            Instruction::Getfield(_)
                | Instruction::Putfield(_)
                | Instruction::Invokevirtual(_)
                | Instruction::Invokespecial(_)
        ) {
            return Ok(());
        }
        let Some(receiver_desc) = access.receiver else {
            return Ok(());
        };
        let Some(recv_name) = descriptor_to_internal_name(receiver_desc) else {
            return Ok(());
        };
        if recv_name.as_java_str() == self.class.java_name() {
            return Ok(());
        }
        // JLS §10.7 / JVMS §4.10.1.8: array.clone() is public even when referenced through
        // java/lang/Object.clone()Ljava/lang/Object; (as emitted by kotlinc and older javac).
        if recv_name.as_bytes().starts_with(b"[")
            && access.name.as_bytes() == b"clone"
            && access.descriptor.as_bytes() == b"()Ljava/lang/Object;"
        {
            return Ok(());
        }
        if !self.has_cross_package_protected_super_member(access) {
            return Ok(());
        }
        let Some(declarer) = self.find_protected_declarer(access) else {
            return Ok(());
        };
        if self.class.same_runtime_package(&declarer).unwrap_or(true) {
            return Ok(());
        }
        if !Self::is_class_subclass(self.class, declarer.java_name()) {
            return Ok(());
        }
        if !self.is_subclass(recv_name.as_java_str(), self.class.java_name())? {
            return Err(
                ristretto_classfile::verifiers::error::VerifyError::VerifyError(format!(
                    "Bad access to protected member {}.{} from {}",
                    access.owner, access.name, access.current_class
                )),
            );
        }
        Ok(())
    }

    fn is_subclass(
        &self,
        subclass: &JavaStr,
        superclass: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<bool> {
        if subclass == superclass || superclass.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        if subclass.as_bytes().starts_with(b"[") || superclass.as_bytes().starts_with(b"[") {
            return Ok(false);
        }
        if let Some(sub_cls) = self.lookup(subclass) {
            return Ok(Self::is_class_subclass(sub_cls, superclass));
        }
        Ok(true)
    }

    fn is_assignable(
        &self,
        target: &JavaStr,
        source: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<bool> {
        if target == source || target.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        if source.as_bytes().starts_with(b"[") {
            if matches!(
                target.as_bytes(),
                b"java/lang/Object" | b"java/lang/Cloneable" | b"java/io/Serializable"
            ) {
                return Ok(true);
            }
            if target.as_bytes().starts_with(b"[") {
                return Ok(true);
            }
            return Ok(false);
        }
        if target.as_bytes().starts_with(b"[") {
            return Ok(false);
        }
        // JVMS §4.10.1.2: bytecode verifier treats interface targets as assignable from any reference.
        match self.lookup(target) {
            Some(target_cls) if target_cls.is_interface() => return Ok(true),
            None if !self.is_attempted(target) => return Ok(true),
            _ => {}
        }
        if let Some(source_cls) = self.lookup(source) {
            return Ok(Self::is_class_subclass(source_cls, target));
        }
        Ok(true)
    }

    fn common_superclass(
        &self,
        class1: &JavaStr,
        class2: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<JavaString> {
        if class1 == class2 {
            return Ok(class1.to_owned());
        }
        if class1.as_bytes() == b"java/lang/Object"
            || class2.as_bytes() == b"java/lang/Object"
            || class1.as_bytes().starts_with(b"[")
            || class2.as_bytes().starts_with(b"[")
        {
            return Ok(JavaString::from("java/lang/Object"));
        }
        let c1 = self.lookup(class1);
        let c2 = self.lookup(class2);
        if let (Some(c1), Some(c2)) = (c1, c2) {
            let mut ancestors = HashSet::new();
            let mut cur = Some(c1.clone());
            while let Some(cls) = cur {
                ancestors.insert(cls.name().to_string());
                cur = cls.parent().ok().flatten();
            }
            let mut cur = Some(c2.clone());
            while let Some(cls) = cur {
                if ancestors.contains(cls.name()) {
                    return Ok(cls.java_name().to_owned());
                }
                cur = cls.parent().ok().flatten();
            }
        }
        Ok(JavaString::from("java/lang/Object"))
    }
}

/// Account locally while synchronous dispatch owns execution. Commit before any suspension,
/// method call, exception handling or return, so reentrant Java execution sees the current count.
#[derive(Debug)]
pub(crate) struct InstructionBudget<'a> {
    thread: &'a Thread,
    remaining: u32,
    consumed: u32,
}

impl InstructionBudget<'_> {
    /// The caller must stop dispatch when this returns true, before executing that bytecode.
    #[inline]
    #[must_use]
    pub(crate) fn record(&mut self) -> bool {
        self.consumed += 1;
        self.remaining -= 1;
        self.remaining == 0
    }
}

impl Drop for InstructionBudget<'_> {
    fn drop(&mut self) {
        if self.consumed != 0 {
            self.thread
                .instruction_yield_count
                .fetch_add(self.consumed, Ordering::Relaxed);
        }
    }
}

/// Ordinary frames pay only for the optional pointer. A synchronized method
/// keeps its receiver or class mirror rooted until after monitor release.
#[derive(Debug, Default)]
pub(crate) struct MonitorGuard(Option<Box<MethodMonitor>>);

#[derive(Debug)]
struct MethodMonitor {
    monitor_id: i64,
    monitor: Arc<ristretto_types::monitor::Monitor>,
    thread_id: u64,
    released: bool,
    object: Value,
}

impl MonitorGuard {
    pub(crate) fn held(
        monitor_id: i64,
        monitor: Arc<ristretto_types::monitor::Monitor>,
        thread_id: u64,
        object: Value,
    ) -> Self {
        Self(Some(Box::new(MethodMonitor {
            monitor_id,
            monitor,
            thread_id,
            released: false,
            object,
        })))
    }

    fn monitor_info(&self) -> Option<(i64, Value)> {
        self.0
            .as_ref()
            .filter(|m| !m.released)
            .map(|m| (m.monitor_id, m.object.clone()))
    }

    fn is_held(&self) -> bool {
        self.0.is_some()
    }

    fn release(&mut self) -> Result<()> {
        if let Some(mut held) = self.0.take() {
            held.released = true;
            held.monitor.release(held.thread_id)?;
        }
        Ok(())
    }
}

impl Drop for MethodMonitor {
    fn drop(&mut self) {
        if !self.released {
            let _ = self.monitor.release(self.thread_id);
        }
    }
}

/// Remove an in-progress class verification guard even when verification fails or panics.
struct ClassVerifyingGuard<'a> {
    verifying: &'a Mutex<HashSet<usize>>,
    class_ptr: Option<usize>,
}

impl Drop for ClassVerifyingGuard<'_> {
    fn drop(&mut self) {
        if let Some(ptr) = self.class_ptr.take()
            && let Ok(mut set) = self.verifying.lock()
        {
            set.remove(&ptr);
        }
    }
}

/// Remove an in-progress Java class lookup even when loading fails or panics.
struct ClassLoadingGuard<'a> {
    loading: &'a Mutex<HashSet<(ristretto_gc::ObjectId, String)>>,
    name: Option<(ristretto_gc::ObjectId, String)>,
}

impl Drop for ClassLoadingGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take()
            && let Ok(mut set) = self.loading.lock()
        {
            set.remove(&name);
        }
    }
}

#[derive(Debug)]
struct StackEntry {
    frame: Arc<Frame>,
    state: Option<FrameState>,
    slots: usize,
    has_return_type: bool,
    is_jit: bool,
    monitor: MonitorGuard,
    _scoped_access: Option<Arc<ScopedAccess>>,
    pop_frame_args: Option<Vec<Value>>,
}

/// A small, bounded cache retains both identities, including synthetic methods and loaders.
#[derive(Debug)]
struct InterpretedTarget {
    class: Arc<Class>,
    method: Arc<Method>,
}

#[derive(Debug)]
struct JavaStack {
    entries: Vec<StackEntry>,
    free_frames: Vec<Arc<Frame>>,
    free_states: Vec<FrameState>,
    pooled_slots: usize,
    used_slots: usize,
    max_slots: usize,
    overflow_reserve_depth: usize,
    native_reentry_depth: usize,
    interpreted_targets: [Option<InterpretedTarget>; 64],
}

impl JavaStack {
    fn new(max_slots: usize) -> Self {
        let entry_capacity = max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        Self {
            entries: Vec::with_capacity(entry_capacity),
            free_frames: Vec::new(),
            free_states: Vec::new(),
            pooled_slots: 0,
            used_slots: 0,
            max_slots,
            overflow_reserve_depth: 0,
            native_reentry_depth: 0,
            interpreted_targets: std::array::from_fn(|_| None),
        }
    }

    /// Intrinsics, synchronization and JIT decisions must use the full dispatch boundary.
    /// The registry and compiler configuration are immutable for the lifetime of this VM.
    #[cfg(test)]
    fn can_push_interpreted(&mut self, vm: &VM, call: &MethodCall) -> bool {
        self.can_push_interpreted_in(vm, call, false)
    }

    fn can_push_interpreted_in(
        &mut self,
        vm: &VM,
        call: &MethodCall,
        in_continuation: bool,
    ) -> bool {
        if vm.is_debug_active()
            || (!in_continuation
                && vm
                    .compiler()
                    .is_some_and(|compiler| !compiler.is_interpreted()))
            || call.method.is_native()
            || call.method.is_scoped_memory_access()
            || call
                .method
                .access_flags()
                .contains(MethodAccessFlags::SYNCHRONIZED)
        {
            return false;
        }
        if let crate::frame::IntrinsicBinding::Resolved(intrinsic) = call.intrinsic {
            return intrinsic.is_none();
        }
        let identity = Arc::as_ptr(&call.method) as usize;
        let index = (identity >> 4) % self.interpreted_targets.len();
        let Some(slot) = self.interpreted_targets.get_mut(index) else {
            return false;
        };
        if let Some(target) = slot
            && Arc::ptr_eq(&target.class, &call.class)
            && Arc::ptr_eq(&target.method, &call.method)
        {
            return true;
        }
        if vm
            .method_registry()
            .method(
                call.class.name(),
                call.method.name(),
                call.method.descriptor(),
            )
            .is_some()
        {
            return false;
        }
        *slot = Some(InterpretedTarget {
            class: call.class.clone(),
            method: call.method.clone(),
        });
        true
    }

    fn push_interpreted(
        &mut self,
        thread: &Thread,
        vm: &VM,
        call: MethodCall,
    ) -> Result<Option<Vec<Value>>> {
        let MethodCall {
            class,
            method,
            parameters,
            has_return_type,
            ..
        } = call;
        let slots = Frame::stack_slots_for(&method)?;
        let used_slots = self.checked_used_slots(slots, &class, &method)?;
        let mut state = self.take_state();
        if thread.gc_context.is_some() {
            // Fresh or recycled states are always empty, so unpinning drops no live roots.
            let _ = state.unpin_for_sync(vm.garbage_collector());
        }
        let caller = self
            .entries
            .last_mut()
            .and_then(|entry| entry.state.as_mut());
        let deferred = parameters.initialize(&mut state, &class, &method, caller)?;
        let frame = self.take_frame(&thread.thread, &class, &method);
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor: MonitorGuard::default(),
            _scoped_access: None,
            pop_frame_args: None,
        });
        #[cfg(feature = "execution-profile")]
        vm.execution_recorder.interpreted(&class, &method);
        Ok(deferred)
    }

    fn frames(&self) -> Vec<Arc<Frame>> {
        self.entries
            .iter()
            .map(|entry| entry.frame.clone())
            .collect()
    }

    fn push(
        &mut self,
        frame: Arc<Frame>,
        state: FrameState,
        has_return_type: bool,
        monitor: MonitorGuard,
        scoped_access: Option<Arc<ScopedAccess>>,
        pop_frame_args: Option<Vec<Value>>,
    ) -> Result<()> {
        let slots = frame.stack_slots()?;
        let used_slots = self.checked_used_slots(slots, frame.class(), frame.method())?;
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor,
            _scoped_access: scoped_access,
            pop_frame_args,
        });
        Ok(())
    }

    fn check_capacity(&self, slots: usize, class: &Class, method: &Method) -> Result<()> {
        self.checked_used_slots(slots, class, method).map(drop)
    }

    fn checked_used_slots(&self, slots: usize, class: &Class, method: &Method) -> Result<usize> {
        let reserve = if self.overflow_reserve_depth == 0 {
            0
        } else {
            STACK_OVERFLOW_RESERVE_SLOTS
        };
        let limit = self
            .max_slots
            .checked_add(reserve)
            .ok_or_else(|| InternalError("Java stack limit overflow".to_string()))?;
        let used_slots = self
            .used_slots
            .checked_add(slots)
            .ok_or_else(|| InternalError("Java stack slot count overflow".to_string()))?;
        if used_slots > limit {
            if self.overflow_reserve_depth == 0 {
                return Err(StackOverflowError(
                    [class.name(), ".", method.name(), method.descriptor()].concat(),
                )
                .into());
            }
            return Err(InternalError(
                "StackOverflowError emergency reserve exhausted".to_string(),
            ));
        }
        Ok(used_slots)
    }

    fn push_jit(
        &mut self,
        frame: Arc<Frame>,
        has_return_type: bool,
        monitor: MonitorGuard,
    ) -> Result<()> {
        let slots = frame.stack_slots()?;
        let used_slots = self.checked_used_slots(slots, frame.class(), frame.method())?;
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: None,
            slots,
            has_return_type,
            is_jit: true,
            monitor,
            _scoped_access: None,
            pop_frame_args: None,
        });
        Ok(())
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
    fn push_fast_shadow_frame(&mut self, frame: Arc<Frame>) {
        // Mirror an already-active native Fast-JIT shadow frame without charging Java stack slots,
        // so stack-trace synchronization still succeeds during StackOverflowError construction.
        self.entries.push(StackEntry {
            frame,
            state: None,
            slots: 0,
            has_return_type: false,
            is_jit: true,
            monitor: MonitorGuard(None),
            _scoped_access: None,
            pop_frame_args: None,
        });
    }

    fn pop(&mut self) -> Option<StackEntry> {
        let entry = self.entries.pop()?;
        self.used_slots = self.used_slots.saturating_sub(entry.slots);
        Some(entry)
    }

    fn take_frame(
        &mut self,
        thread: &Weak<Thread>,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Arc<Frame> {
        while let Some(mut frame) = self.free_frames.pop() {
            if let Some(metadata) = Arc::get_mut(&mut frame) {
                metadata.reset(class, method);
                return frame;
            }
        }
        Arc::new(Frame::new(thread, class, method))
    }

    fn take_state(&mut self) -> FrameState {
        let state = self.free_states.pop().unwrap_or_default();
        self.pooled_slots -= state.capacity();
        state
    }

    fn recycle(&mut self, frame: Arc<Frame>, state: Option<FrameState>) {
        let limit = self.max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        if let Some(mut state) = state {
            state.clear();
            let capacity = state.capacity();
            if capacity <= limit.saturating_sub(self.pooled_slots) && self.free_states.len() < limit
            {
                self.pooled_slots += capacity;
                self.free_states.push(state);
            }
        }
        // Retained Arc/Weak snapshots must continue to describe the original invocation.
        if Arc::strong_count(&frame) == 1
            && Arc::weak_count(&frame) == 0
            && self.free_frames.len() < limit
        {
            self.free_frames.push(frame);
        }
    }
}

enum DispatchResult {
    FramePushed,
    Completed(Option<Value>),
}

enum InterpreterExit {
    Boundary(BatchExit),
    Completed(Option<Value>),
}

struct ExecutionBoundary<'a> {
    thread: &'a Thread,
    depth: usize,
    monitor_checkpoint: u64,
    completed: bool,
}

impl Drop for ExecutionBoundary<'_> {
    fn drop(&mut self) {
        while self.thread.stack.read().entries.len() > self.depth {
            let _ = self.thread.pop_frame();
        }
        if !self.completed {
            self.thread
                .explicit_monitors
                .cancel_since(self.monitor_checkpoint);
        }
    }
}

/// Mutable interpreter storage is leased without holding a lock across Java execution.
/// Dropping a suspended future restores the lease before `ExecutionBoundary` unwinds its frames.
struct ActiveFrame<'a> {
    thread: &'a Thread,
    depth: usize,
    frame: Arc<Frame>,
    state: FrameState,
}

impl Drop for ActiveFrame<'_> {
    fn drop(&mut self) {
        let mut unpinned = (None, None);
        {
            let mut stack = self.thread.stack.write();
            if let Some(entry) = stack.entries.get_mut(self.depth)
                && Arc::ptr_eq(&entry.frame, &self.frame)
            {
                debug_assert!(entry.state.is_none());
                let mut state = std::mem::take(&mut self.state);
                if self.thread.gc_context.is_some() {
                    unpinned = state.take_pinned();
                }
                entry.state = Some(state);
            }
        }
        // Release pinned GlobalRoots strictly after `entry.state` is visible to `FrameRootScanner`
        // and after `self.thread.stack` is unlocked.
        drop(unpinned);
    }
}

pub(crate) struct StackOverflowReserve<'a> {
    thread: &'a Thread,
}

impl Drop for StackOverflowReserve<'_> {
    fn drop(&mut self) {
        let mut stack = self.thread.stack.write();
        stack.overflow_reserve_depth = stack.overflow_reserve_depth.saturating_sub(1);
    }
}

struct NativeReentryGuard<'a> {
    thread: &'a Thread,
}

impl Drop for NativeReentryGuard<'_> {
    fn drop(&mut self) {
        let mut stack = self.thread.stack.write();
        stack.native_reentry_depth = stack.native_reentry_depth.saturating_sub(1);
    }
}

/// A state that is used to park a thread.  The thread will be parked until it is unparked by
/// another thread or interrupted.
#[derive(Debug)]
struct ParkState {
    permit: AtomicBool,
    interrupted: AtomicBool,
    notify: Notify,
}

impl ParkState {
    /// Create a new `ParkState`.
    fn new() -> Self {
        Self {
            permit: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }
}

/// A thread is a single sequential flow of control within a program. It has its own call stack
/// and program counter.
///
/// # References
/// Cooperative per-thread suspension and asynchronous stop state (`Thread.suspend0`,
/// `Thread.resume0`, `Thread.stop0`).
#[derive(Debug, Default)]
struct ThreadControlState {
    /// Fast-path indicator checked at interpreter safepoints; true whenever `suspended` or
    /// `has_pending_stop` is set.
    pending: AtomicBool,
    suspended: AtomicBool,
    has_pending_stop: AtomicBool,
    pending_stop: Mutex<Option<Value>>,
    notify: Notify,
}

/// - [JVMS §2.5.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.5.2)
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
pub struct Thread {
    id: u64,
    logical_thread_id: AtomicU64,
    vm: Weak<VM>,
    thread: Weak<Self>,
    name: Arc<RwLock<String>>,
    carrier_object: Arc<RwLock<Value>>,
    current_thread: Arc<RwLock<Value>>,
    scoped_value_cache: Arc<RwLock<Value>>,
    mounted_continuations: parking_lot::RwLock<Vec<MountedContinuation>>,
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
    park_state: ParkState,
    thread_control: ThreadControlState,
    debug_exempt: bool,
    pub(crate) metrics: ristretto_types::ThreadMetrics,
}

impl Thread {
    /// Returns this thread's registered GC execution context, if enabled.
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
    #[inline]
    pub(crate) fn gc_context(&self) -> Option<&ristretto_gc::ExecutionContext> {
        self.gc_context.as_ref()
    }

    /// Synchronizes active direct-JIT and inlined `FastShadowFrame`s onto this thread's Java call
    /// stack across a slow-path or exception boundary so `Throwable.fillInStackTrace()`,
    /// `StackWalker`, and `@CallerSensitive` lookups observe exact classes, methods, and BCIs.
    ///
    /// Updates the existing entry frame's PC to `entry_bci` (if provided) and pushes `extra_frames`
    /// in outermost-to-innermost order, returning the number of frames pushed.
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

    fn new_inner(vm: &Weak<VM>, id: u64, debug_exempt: bool) -> Arc<Self> {
        let vm_ref = vm.clone();
        let max_stack_size = vm.upgrade().map_or(DEFAULT_MAX_JAVA_STACK_SIZE, |vm| {
            vm.configuration().max_java_stack_size()
        });
        let gc_context = vm.upgrade().and_then(|vm| {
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
            thread: thread.clone(),
            name: Arc::new(RwLock::new(name)),
            carrier_object: Arc::new(RwLock::new(java_object.clone())),
            current_thread: Arc::new(RwLock::new(java_object)),
            scoped_value_cache: Arc::new(RwLock::new(Value::Object(None))),
            mounted_continuations: parking_lot::RwLock::new(Vec::new()),
            pin_count: AtomicU32::new(0),
            stack: parking_lot::RwLock::new(JavaStack::new(max_stack_slots)),
            instruction_yield_count: AtomicU32::new(0),
            explicit_monitors: ExplicitMonitors::default(),
            gc_context,
            java_cl_loading: Mutex::new(HashSet::new()),
            transforming_classes: Mutex::new(HashSet::new()),
            verifying_classes: Mutex::new(HashSet::new()),
            park_state: ParkState::new(),
            thread_control: ThreadControlState::default(),
            debug_exempt,
            metrics: ristretto_types::ThreadMetrics::new(),
        });
        if let Some(context) = &thread.gc_context {
            let weak_thread = Arc::downgrade(&thread);
            let scanner: ristretto_gc::handshake::FrameRootScanner = Box::new(move |visitor| {
                if let Some(thread) = weak_thread.upgrade() {
                    let stack = thread.stack.read();
                    for entry in &stack.entries {
                        if let Some(state) = &entry.state {
                            state.visit_roots(visitor);
                        }
                    }
                }
            });
            if let Ok(mut guard) = context.slot().frame_root_scanner.lock() {
                *guard = Some(scanner);
            }
        }
        thread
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

    pub(crate) fn instruction_budget(&self) -> InstructionBudget<'_> {
        let count = self.instruction_yield_count.load(Ordering::Relaxed);
        InstructionBudget {
            thread: self,
            remaining: INSTRUCTION_YIELD_COUNT - count % INSTRUCTION_YIELD_COUNT,
            consumed: 0,
        }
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

    /// Set the carrier Java thread object for this platform thread.
    pub async fn set_java_object(&self, new_java_object: Value) {
        {
            let mut carrier = self.carrier_object.write().await;
            *carrier = new_java_object.clone();
        }
        {
            let mut current = self.current_thread.write().await;
            *current = new_java_object;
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
        {
            let mut current = self.current_thread.write().await;
            *current = new_current_thread;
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
        Ok(self.stack.read().frames())
    }

    /// Get the current frame in the thread.
    ///
    /// # Errors
    ///
    /// if the current frame cannot be accessed.
    pub fn current_frame(&self) -> Result<Arc<Frame>> {
        let stack = self.stack.read();
        let entry = stack
            .entries
            .last()
            .ok_or_else(|| InternalError("No frame".to_string()))?;
        Ok(entry.frame.clone())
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
        self.unpark();
    }

    /// Return `true` if a stop throwable is pending delivery on this thread.
    #[inline]
    pub fn has_pending_stop(&self) -> bool {
        self.thread_control.has_pending_stop.load(Ordering::Acquire)
    }

    #[inline]
    fn has_thread_control_event(&self) -> bool {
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
        self.unpark();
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

        // Register for notification before sleeping
        let notified = self.park_state.notify.notified();

        tokio::select! {
            biased;  // Prefer checking sleep completion first

            () = tokio::time::sleep(duration) => {
                // Sleep completed normally
                false
            }
            () = notified => {
                // We were notified; check if it was an interrupt (not an async stop)
                if self.has_pending_stop() {
                    false
                } else {
                    self.is_interrupted(true)
                }
            }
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
                if self.is_interrupted(false)
                    || self.has_pending_stop()
                    || self.park_state.permit.swap(false, Ordering::Acquire)
                {
                    break;
                }
                notified.await;
            }
        } else if is_absolute {
            // Absolute timestamp (milliseconds since epoch)
            let now = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|error| RuntimeException(format!("Time went backwards: {error}")))?
                    .as_millis(),
            )?;
            let duration = if time > now {
                time.saturating_sub(now)
            } else {
                0
            };
            let deadline = Instant::now() + Duration::from_millis(duration);

            let notified = self.park_state.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_interrupted(false)
                && !self.has_pending_stop()
                && !self.park_state.permit.swap(false, Ordering::Acquire)
            {
                let _ = timeout_at(deadline, notified).await;
                self.park_state.permit.swap(false, Ordering::Acquire);
            }
        } else {
            // Relative duration in nanoseconds
            let duration = Duration::from_nanos(time);
            let deadline = Instant::now() + duration;

            let notified = self.park_state.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_interrupted(false)
                && !self.has_pending_stop()
                && !self.park_state.permit.swap(false, Ordering::Acquire)
            {
                let _ = timeout_at(deadline, notified).await;
                self.park_state.permit.swap(false, Ordering::Acquire);
            }
        }
        Ok(())
    }

    /// Unpark the thread if it is parked.
    pub fn unpark(&self) {
        self.park_state.permit.store(true, Ordering::Release);
        self.park_state.notify.notify_one();
    }

    /// Get a class and ensure it is initialized.
    ///
    /// This implements the class initialization procedure as specified in
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2):
    ///
    /// 1. If the class is already initialized, return immediately
    /// 2. If the class is in an erroneous state, throw `NoClassDefFoundError`
    /// 3. If the class is being initialized by the current thread, return (recursive initialization)
    /// 4. If the class is being initialized by another thread, wait and recheck
    /// 5. Mark the class as being initialized by the current thread
    /// 6. Initialize the direct superclass first (recursive)
    /// 7. Execute `<clinit>` for this class
    /// 8. If `<clinit>` throws, mark as Erroneous and throw `ExceptionInInitializerError`
    /// 9. Mark the class as Initialized
    ///
    /// Note: This implementation does NOT initialize interfaces as part of class initialization
    /// unless explicitly triggered per
    /// [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1).
    ///
    /// # References
    ///
    /// - [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5)
    /// - [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class<S: AsRef<str> + Send>(&self, class_name: S) -> Result<Arc<Class>> {
        let class_name = class_name.as_ref();
        let java_str = JavaStr::cow_from_str(class_name);
        self.class_java_str(&java_str).await
    }

    /// Load, link, and initialize a class from a `JavaStr` reference.
    ///
    /// This is the primary class loading entry point. It accepts `&JavaStr` directly
    /// (e.g., from the constant pool) and pushes it through the entire loading chain,
    /// avoiding unnecessary string conversions.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class_java_str(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        // Load the class; the class tracks its own initialization state
        let class = self.load_and_link_class(class_name).await?;

        // Perform lazy, recursive initialization
        self.initialize_class(&class).await?;

        Ok(class)
    }

    /// Load and link a class without initializing it.
    ///
    /// This loads the class and resolves its superclass and interfaces (linking), but does not
    /// trigger initialization.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or linked
    #[async_method]
    pub(crate) async fn load_and_link_class(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let class = {
            let class_loader_lock = vm.class_loader();
            let class_loader = class_loader_lock.read().await.clone();
            match self
                .load_class_with_instrumentation(&class_loader, class_name)
                .await
            {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Per JVM spec §5.3, when a class D references class C, the JVM must
                    // use D's defining classloader to load C.  If D was loaded by a
                    // user-defined (Java) classloader, the JVM invokes loadClass() on it.
                    match self.load_class_via_java_classloader(None, class_name).await {
                        Ok(c) => c,
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        };

        self.link_class(class).await
    }

    /// Load a symbolic reference through the referring class's defining loader.
    #[async_method]
    pub(crate) async fn load_referenced_class(
        &self,
        caller: &Arc<Class>,
        name: &JavaStr,
    ) -> Result<Arc<Class>> {
        if caller.java_name() == name {
            return self.link_class(caller.clone()).await;
        }
        // Primitive mirrors are VM-defined and never go through Java loadClass.
        if matches!(
            name.as_bytes(),
            b"boolean"
                | b"byte"
                | b"char"
                | b"double"
                | b"float"
                | b"int"
                | b"long"
                | b"short"
                | b"void"
        ) {
            return self.load_and_link_class(name).await;
        }
        if let Some(loader) = caller.class_loader()? {
            // A custom loader may delegate outside its parent chain or reject a
            // parent definition. Honor its initiating cache and Java policy first.
            if loader.loader_type().is_none()
                && let Some(java_loader) = loader.object().await
            {
                let class = self
                    .load_class_via_java_classloader(Some(java_loader), name)
                    .await?;
                return self.link_class(class).await;
            }
            let class = match self.load_class_with_instrumentation(&loader, name).await {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Java-defined loaders register definitions through the existing native
                    // defineClass bridge. Preserve that fallback after the defining loader.
                    self.load_class_via_java_classloader(loader.object().await, name)
                        .await?
                }
                Err(error) => return Err(error),
            };
            return self.link_class(class).await;
        }
        self.load_and_link_class(name).await
    }

    /// Synthesize and link an array from its resolved component without initialization.
    pub(crate) async fn array_class(
        &self,
        component: &Arc<Class>,
        dimensions: usize,
    ) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.class_loader().read().await.clone();
        let class = loader.array_class(component, dimensions).await?;
        self.link_class(class).await
    }

    /// Resolve and link an array's component without losing its defining loader.
    pub(crate) async fn array_component_class(&self, array: &Arc<Class>) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.class_loader().read().await.clone();
        let component = loader
            .array_component_class(array)
            .await?
            .ok_or_else(|| InternalError([array.name(), " is not an array"].concat()))?;
        self.link_class(component).await
    }

    fn is_magic_accessor(class: &Arc<Class>) -> bool {
        let mut current = class.parent().ok().flatten();
        while let Some(parent) = current {
            if matches!(
                parent.name(),
                "sun/reflect/MagicAccessorImpl" | "jdk/internal/reflect/MagicAccessorImpl"
            ) {
                return true;
            }
            current = parent.parent().ok().flatten();
        }
        false
    }

    fn should_verify_class(vm: &Arc<VM>, class: &Arc<Class>) -> bool {
        if class.is_array() || class.is_primitive() {
            return false;
        }
        match vm.configuration().verify_mode() {
            VerifyMode::All => true,
            VerifyMode::Remote => {
                let is_bootstrap =
                    class
                        .class_loader()
                        .ok()
                        .flatten()
                        .is_some_and(|class_loader| {
                            class_loader.loader_type() == Some(ClassLoaderType::Bootstrap)
                        });
                let is_vm_anonymous = class.dynamic_nest_host().is_some() && !class.is_hidden();
                !is_bootstrap && !is_vm_anonymous && !Self::is_magic_accessor(class)
            }
            VerifyMode::None => false,
        }
    }

    fn insert_hierarchy(map: &mut HashMap<String, Arc<Class>>, class: &Arc<Class>) {
        let mut stack = vec![class.clone()];
        while let Some(cur) = stack.pop() {
            let name = cur.name().to_string();
            if map.contains_key(&name) {
                continue;
            }
            map.insert(name, cur.clone());
            if let Ok(Some(parent)) = cur.parent() {
                stack.push(parent);
            }
            if let Ok(interfaces) = cur.interfaces() {
                for iface in interfaces {
                    stack.push(iface);
                }
            }
        }
    }

    async fn verify_class_with_demand_loading(
        &self,
        class: &Arc<Class>,
    ) -> std::result::Result<(), String> {
        let mut resolved = HashMap::new();
        Self::insert_hierarchy(&mut resolved, class);
        let mut attempted: HashSet<String> = HashSet::new();
        attempted.insert(class.name().to_string());

        for _ in 0..32 {
            let context = RuntimeVerificationContext {
                class,
                resolved: &resolved,
                attempted: &attempted,
                missing: RefCell::new(Vec::new()),
            };
            let result = verify_class(class.class_file(), &context, &VerifierConfig::default())
                .map(|_| ())
                .map_err(|error| error.to_string());
            let missing = context.missing.into_inner();
            if missing.is_empty() {
                return result;
            }
            let mut loaded_any = false;
            for name in missing {
                let name_str = name.to_str_lossy().into_owned();
                if !attempted.insert(name_str.clone()) || resolved.contains_key(&name_str) {
                    continue;
                }
                if let Ok(loaded) = self.load_referenced_class(class, name.as_java_str()).await {
                    Self::insert_hierarchy(&mut resolved, &loaded);
                    loaded_any = true;
                }
            }
            if !loaded_any {
                return result;
            }
        }

        let context = RuntimeVerificationContext {
            class,
            resolved: &resolved,
            attempted: &attempted,
            missing: RefCell::new(Vec::new()),
        };
        verify_class(class.class_file(), &context, &VerifierConfig::default())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn verify_class_if_needed(&self, vm: &Arc<VM>, class: &Arc<Class>) -> Result<()> {
        if !Self::should_verify_class(vm, class) {
            return Ok(());
        }
        if class.is_verified() {
            if let Err(error) = class.verify_cached_with(|| Ok(())) {
                let class_name = class.name();
                return Err(VerifyError(format!(
                    "Verification failed for class {class_name}: {error}"
                ))
                .into());
            }
            return Ok(());
        }
        let class_ptr = Arc::as_ptr(class) as usize;
        {
            let Ok(mut set) = self.verifying_classes.lock() else {
                return Ok(());
            };
            if !set.is_empty() {
                return Ok(());
            }
            set.insert(class_ptr);
        }
        let _verifying_guard = ClassVerifyingGuard {
            verifying: &self.verifying_classes,
            class_ptr: Some(class_ptr),
        };
        let verify_start = ristretto_types::metrics::monotonic_now();
        let verification_result = self.verify_class_with_demand_loading(class).await;
        if let Some(start) = verify_start {
            let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            ristretto_types::VM::metrics(&**vm).record_class_verified(elapsed_ns);
        }
        if let Err(error) = class.verify_cached_with(|| verification_result) {
            let class_name = class.name();
            return Err(VerifyError(format!(
                "Verification failed for class {class_name}: {error}"
            ))
            .into());
        }
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    #[async_method]
    async fn link_class(&self, class: Arc<Class>) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let class_name = class.name();
        // Check class version and preview compatibility
        let cf_major = class.class_file().version.major();
        let cf_minor = class.class_file().version.minor();
        let vm_major = vm.java_class_file_version().major();
        if cf_major > vm_major {
            return Err(UnsupportedClassFileVersion(cf_major));
        }
        if cf_minor == JAVA_PREVIEW_MINOR_VERSION
            && (!vm.preview_features() || cf_major != vm_major)
        {
            return Err(UnsupportedClassVersionError(format!(
                "preview class file version {cf_major}.{cf_minor} is not supported"
            ))
            .into());
        }

        if class.is_linked() {
            self.verify_class_if_needed(&vm, &class).await?;
            return Ok(class);
        }
        let link_start = ristretto_types::metrics::monotonic_now();

        let derivation_guard = if class.is_array() || class.is_primitive() {
            None
        } else {
            let loader_id = class
                .class_loader()?
                .as_ref()
                .map_or(0, |loader| Arc::as_ptr(loader) as usize);
            let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
            Some(registry.begin_derivation(self.logical_thread_id(), loader_id, class_name)?)
        };

        if class.is_array() {
            // The VM synthesizes array hierarchies. Their supertypes always come from the
            // bootstrap loader, regardless of the component's defining loader or its policy.
            let loader = vm.class_loader().read().await.clone();
            let bootstrap = loader.bootstrap().await?;
            let parent = bootstrap
                .load(JavaStr::try_from_str("java/lang/Object")?)
                .await?;
            let mut interfaces = Vec::with_capacity(2);
            for name in ["java/lang/Cloneable", "java/io/Serializable"] {
                interfaces.push(bootstrap.load(JavaStr::try_from_str(name)?).await?);
            }
            class.set_parent(Some(parent))?;
            class.set_interfaces(interfaces)?;
        }

        // Link: resolve interfaces and recursively link them
        if !class.class_file().interfaces.is_empty() && class.interfaces()?.is_empty() {
            let interface_indices: Vec<u16> = class.class_file().interfaces.clone();
            let mut interfaces = Vec::with_capacity(interface_indices.len());
            for interface_index in interface_indices {
                let interface_name = class.constant_pool().try_get_class(interface_index)?;
                if interface_name == class.java_name() {
                    return Err(
                        crate::JavaError::ClassCircularityError(class_name.to_owned()).into(),
                    );
                }
                let interface_class = self.load_referenced_class(&class, interface_name).await?;
                interfaces.push(interface_class);
            }
            class.set_interfaces(interfaces)?;
        }

        // Link: resolve superclass and recursively link the entire superclass chain
        if class.parent()?.is_none() && class.name() != "java/lang/Object" {
            let super_class_index = class.class_file().super_class;
            let super_class_name = if super_class_index == 0 {
                JavaStr::try_from_str("java/lang/Object")?
            } else {
                class.constant_pool().try_get_class(super_class_index)?
            };
            if super_class_name == class.java_name() {
                return Err(crate::JavaError::ClassCircularityError(class_name.to_owned()).into());
            }
            let super_class = self.load_referenced_class(&class, super_class_name).await?;
            class.set_parent(Some(super_class))?;
        }

        // Native definition paths can install links before the interpreter sees the class.
        if let Some(parent) = class.parent()?
            && !parent.is_linked()
        {
            self.link_class(parent).await?;
        }
        for interface in class.interfaces()? {
            if !interface.is_linked() {
                self.link_class(interface).await?;
            }
        }

        class.validate_hierarchy()?;
        drop(derivation_guard);
        self.verify_class_if_needed(&vm, &class).await?;
        class.finalize_field_layout()?;
        let method_bytes: u64 = class
            .methods()
            .iter()
            .map(|m| m.code().len() as u64 + 64)
            .sum();
        let total_bytes = 256u64
            .saturating_add((class.class_file().constant_pool.len() as u64).saturating_mul(24))
            .saturating_add((class.class_file().fields.len() as u64).saturating_mul(48))
            .saturating_add(method_bytes);
        let elapsed_ns = link_start.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        ristretto_types::VM::metrics(&*vm).record_class_loaded(
            total_bytes,
            method_bytes,
            elapsed_ns,
        );
        if !self.debug_exempt
            && vm.jvmti_manager().has_class_events()
            && !class.is_array()
            && !class.is_primitive()
        {
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassLoad {
                    thread_id: self.id,
                    class: class.clone(),
                });
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassPrepare {
                    thread_id: self.id,
                    class: class.clone(),
                });
            drop(vm);
            self.service_debug_suspend_simple().await?;
        }
        Ok(class)
    }

    /// Attempt to load a class by invoking `ClassLoader.loadClass()` on the Java classloader
    /// associated with a class on the current call stack.
    ///
    /// Per [JVMS §5.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.3),
    /// when class D references class C, the JVM uses D's defining classloader to load C.  If D
    /// was loaded by a user-defined classloader, the JVM must invoke that classloader's
    /// `loadClass()` method so the classloader can locate, define, and register the class.
    ///
    /// Uses the given loader, or searches the call stack for a Java loader when no referring
    /// class was supplied. The returned mirror identifies the definition, including its loader;
    /// resolving its name again through the VM's application loader would lose that identity.
    async fn load_class_via_java_classloader(
        &self,
        java_loader: Option<Value>,
        class_name: &JavaStr,
    ) -> Result<Arc<Class>> {
        let class_name_str = class_name.to_rust_string();

        // Walk the call stack to find a Java classloader from the referencing class.
        // We must drop the frames lock before invoking any Java methods to avoid
        // deadlocks (execute() modifies frames).
        let java_classloader = java_loader.or_else(|| {
            let stack = self.stack.read();
            let mut found = None;
            for entry in stack.entries.iter().rev() {
                let frame = &entry.frame;
                let class = frame.class();
                if let Ok(Some(mirror)) = class.object()
                    && let Ok(obj) = mirror.as_object_ref()
                    && let Ok(cl) = obj.value("classLoader")
                    && !cl.is_null()
                {
                    found = Some(cl);
                    break;
                }
            }
            found
        });

        let Some(java_classloader) = java_classloader else {
            return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
        };

        let vm = self.vm()?;
        let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
        let dot_name = class_name_str.replace('/', ".");
        if let Some(class) = registry.initiated_class(&java_classloader, &dot_name) {
            return ristretto_intrinsics::java::lang::class::get_class_no_init(self, &class).await;
        }
        let loader = ristretto_types::ClassRegistry::loader(self, &java_classloader).await?;
        if let Some(class) = loader.find_loaded_local(class_name).await {
            return Ok(class);
        }

        // Java loaders resolve component classes, never array descriptors. Resolve
        // the component without initializing it, then synthesize the array from
        // that definition, which may belong to a sibling of the initiating loader.
        if class_name_str.starts_with('[') {
            let Some(component) = class_name_str
                .trim_start_matches('[')
                .strip_prefix('L')
                .and_then(|name| name.strip_suffix(';'))
            else {
                // Primitive arrays are synthesized by the VM, not Java loaders.
                return Ok(loader.load(class_name).await?);
            };
            let component = JavaStr::cow_from_str(component);
            let component =
                Box::pin(self.load_class_via_java_classloader(Some(java_classloader), &component))
                    .await?;
            let component = self.link_class(component).await?;
            let dimensions = class_name_str.len() - class_name_str.trim_start_matches('[').len();
            return Ok(loader.array_class(&component, dimensions).await?);
        }

        let loader_id = match &java_classloader {
            Value::Object(Some(reference)) => reference.identity(),
            _ => return Err(InternalError("invalid Java class loader".to_string())),
        };
        let loading_key = (loader_id, class_name_str.clone());
        // Re-entrance guard: if this class is already being loaded via a Java
        // classloader on this thread, bail out to prevent infinite recursion
        // (e.g. loadClass -> findLoadedClass -> load_and_link -> loadClass …).
        {
            let mut loading = self
                .java_cl_loading
                .lock()
                .map_err(|e| InternalError(e.to_string()))?;
            if !loading.insert(loading_key.clone()) {
                return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
            }
        }

        let mut load_guard = ClassLoadingGuard {
            loading: &self.java_cl_loading,
            name: Some(loading_key.clone()),
        };

        let load_result = async {
            let name_value: Value = dot_name.to_object(self).await?;
            self.invoke(
                "java/lang/ClassLoader",
                "loadClass(Ljava/lang/String;)Ljava/lang/Class;",
                &[java_classloader.clone(), name_value],
            )
            .await
        }
        .await;

        // Explicitly remove the guard before proceeding; disarm the drop.
        load_guard.name.take();
        if let Ok(mut set) = self.java_cl_loading.lock() {
            set.remove(&loading_key);
        }

        let result = load_result?;
        if let Some(value) = &result
            && !value.is_null()
        {
            let class =
                ristretto_intrinsics::java::lang::class::get_class_no_init(self, value).await?;
            loader.record_initiated(&class)?;
            registry.register_initiated_class(
                vm.garbage_collector(),
                &java_classloader,
                &dot_name,
                value,
            );
            return Ok(class);
        }

        Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into())
    }

    /// Initialize a class following
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    /// state machine.
    ///
    /// # Static Field Initialization (JLS §12.4, JVMS §5.5)
    ///
    /// This implements the class initialization procedure where static fields are initialized:
    ///
    /// ## Initialization Order
    ///
    /// 1. **Superclass first**: The direct superclass is initialized before this class
    /// 2. **`<clinit>` execution**: Static field initializers and static blocks execute in textual order
    ///
    /// ## Compile-Time Constants (JLS §15.28)
    ///
    /// Fields with `ConstantValue` attribute (e.g., `static final int X = 42`) are initialized
    /// during the **preparation phase** (class loading), NOT here. Accessing such constants
    /// does NOT trigger class initialization.
    ///
    /// ## Key Behaviors
    ///
    /// - Uses lazy, recursive initialization
    /// - Handles circularity detection (same thread re-enters = OK, different thread = wait)
    /// - Initializes superclass before the class itself
    /// - Does NOT eagerly initialize interfaces per [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1)
    /// - Caches initialization errors permanently
    ///
    /// ## Failure Semantics
    ///
    /// If `<clinit>` throws an exception:
    /// - Static fields may be **partially initialized** (no rollback occurs)
    /// - Class is marked as **Erroneous** (Failed state)
    /// - All future accesses throw `NoClassDefFoundError`
    ///
    /// ## Instance Fields NOT Affected
    ///
    /// Instance fields are NOT initialized here. They are:
    /// - Zeroed during object allocation (`Object::new`)
    /// - Initialized by constructor (`<init>`) during object construction
    ///
    /// # Errors
    ///
    /// if the class initialization fails
    #[async_method]
    pub(crate) async fn initialize_class(&self, class: &Arc<Class>) -> Result<()> {
        self.vm()?.garbage_collector().register_heap_owner(class);
        if !self.claim_class_initialization(class).await? {
            return Ok(());
        }
        let _claim = ClassInitializationGuard {
            class,
            thread_id: self.logical_thread_id(),
        };
        let init_start = ristretto_types::metrics::monotonic_now();
        let result = self.initialize_class_contents(class).await;
        if let Err(error) = &result
            && matches!(
                class.initialization_state()?,
                ristretto_classloader::InitializationState::BeingInitialized { .. }
            )
        {
            class.fail_initialization(error.to_string())?;
        } else if result.is_ok()
            && let Ok(vm) = self.vm()
        {
            let elapsed_ns = init_start.map_or(0, |s| {
                u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
            });
            ristretto_types::VM::metrics(&*vm).record_class_initialized(elapsed_ns);
        }
        result
    }

    /// Waits for another initializer or claims initialization for this thread.
    async fn claim_class_initialization(&self, class: &Arc<Class>) -> Result<bool> {
        use crate::JavaError::NoClassDefFoundError;
        use ristretto_classloader::InitializationAction;

        loop {
            let action = class.begin_initialization(self.logical_thread_id())?;

            // Steps 1 and 3: Already initialized or being initialized by this thread.
            if matches!(
                action,
                InitializationAction::AlreadyInitialized
                    | InitializationAction::AlreadyInitializing
            ) {
                return Ok(false);
            }
            // Step 2: Previously failed, throw NoClassDefFoundError.
            if let InitializationAction::Failed { error } = action {
                return Err(NoClassDefFoundError(error).into());
            }
            if matches!(action, InitializationAction::ShouldInitialize) {
                break;
            }

            // Step 4: Another thread is initializing, wait and recheck. The timeout
            // handles notifications sent before we started waiting.
            let _ =
                tokio::time::timeout(Duration::from_millis(10), class.wait_for_initialization())
                    .await;
        }
        Ok(true)
    }

    /// Collects superinterfaces that declare at least one non-abstract, non-static method,
    /// in JVMS §5.5 step 7 recursive depth-first, left-to-right order.
    fn collect_default_superinterfaces(
        class: &Arc<Class>,
        visited: &mut HashSet<usize>,
        result: &mut Vec<Arc<Class>>,
    ) -> Result<()> {
        for interface in class.interfaces()? {
            let ptr = Arc::as_ptr(&interface) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            Self::collect_default_superinterfaces(&interface, visited, result)?;
            if interface
                .methods()
                .iter()
                .any(|method| !method.is_abstract() && !method.is_static())
            {
                result.push(interface);
            }
        }
        Ok(())
    }

    /// Initializes the superclass, default-method superinterfaces, and static fields after
    /// claiming initialization.
    async fn initialize_class_contents(&self, class: &Arc<Class>) -> Result<()> {
        // Step 7: If C is a class rather than an interface, initialize its superclass first,
        // then any superinterfaces that declare at least one non-abstract, non-static method.
        if !class.is_interface() {
            if let Some(superclass) = class.parent()?
                && let Err(error) = self.initialize_class(&superclass).await
            {
                class.fail_initialization(error.to_string())?;
                return Err(error);
            }

            let mut visited = HashSet::new();
            let mut default_interfaces = Vec::new();
            if let Err(error) =
                Self::collect_default_superinterfaces(class, &mut visited, &mut default_interfaces)
            {
                class.fail_initialization(error.to_string())?;
                return Err(error);
            }
            for interface in default_interfaces {
                if let Err(error) = self.initialize_class(&interface).await {
                    class.fail_initialization(error.to_string())?;
                    return Err(error);
                }
            }
        }

        // Prepare String constants before executing <clinit>.
        if let Err(error) = self.initialize_string_constants(class).await {
            class.fail_initialization(error.to_string())?;
            return Err(error);
        }

        // Step 8: Execute <clinit>, if present.
        if let Some(class_initializer) = class.class_initializer()
            && let Err(error) = self
                .execute(class, &class_initializer, &[] as &[Value])
                .await
        {
            return self.fail_class_initializer(class, error).await;
        }

        // Step 9: Mark the class as initialized, including classes without <clinit>.
        class.complete_initialization()?;

        // Auto-register concrete jdk.jfr.Event subclasses after <clinit> completes unless
        // excluded or marked with @jdk.jfr.Registered(false).
        if ristretto_classloader::jfr::should_auto_register_event_class(class)
            && let Ok(vm) = self.vm()
        {
            if vm.java_class_file_version().major() <= ristretto_classfile::JAVA_8.major() {
                let _ = self
                    .class("jdk/jfr/internal/EventHandlerProxyCreator")
                    .await;
            }
            if let Ok(fr_class) = self.class("jdk/jfr/FlightRecorder").await
                && let Ok(mirror) = class.to_object(self).await
            {
                let _ = self
                    .try_invoke(fr_class.name(), "register(Ljava/lang/Class;)V", &[mirror])
                    .await;
            }
        }
        Ok(())
    }

    /// Marks a failed initializer and preserves Java's throwable wrapping rules.
    async fn fail_class_initializer(&self, class: &Arc<Class>, error: crate::Error) -> Result<()> {
        use crate::JavaError::ExceptionInInitializerError;

        if matches!(
            error,
            crate::Error::Exit(_)
                | crate::Error::ContinuationYield
                | crate::Error::ContinuationPreempt { .. }
        ) {
            return Err(error);
        }

        // Step 8: <clinit> threw, so mark the class as erroneous.
        let error_msg = format!("{error:#}");
        class.fail_initialization(error_msg.clone())?;
        let crate::Error::Throwable(cause) = &error else {
            return Err(ExceptionInInitializerError(error_msg).into());
        };
        let cause_class = cause.as_object_ref()?.class().clone();
        let error_class = self.class("java/lang/Error").await?;
        // JVMS 5.5: Error subclasses propagate unchanged. Other throwables retain
        // their cause in the initialization error.
        if error_class.is_assignable_from(self, &cause_class).await? {
            return Err(error);
        }
        let wrapped = self
            .object(
                "java/lang/ExceptionInInitializerError",
                "Ljava/lang/Throwable;",
                std::slice::from_ref(cause),
            )
            .await?;
        Err(crate::Error::Throwable(wrapped))
    }

    /// Initialize String constants that have a `ConstantValue` attribute.
    ///
    /// Per JVM specification, static final fields with `ConstantValue` attributes should be
    /// initialized during the preparation phase, before `<clinit>` runs. For String constants,
    /// this means creating Java String objects from the constant pool values.
    ///
    /// # Errors
    ///
    /// if the String object cannot be created
    #[async_method]
    async fn initialize_string_constants(&self, class: &Arc<Class>) -> Result<()> {
        let constant_pool = class.constant_pool();

        for field in class.static_fields() {
            // Only process static final fields
            if !field
                .access_flags()
                .contains(FieldAccessFlags::STATIC | FieldAccessFlags::FINAL)
            {
                continue;
            }

            // Only process String fields
            let FieldType::Object(class_name) = field.field_type() else {
                continue;
            };
            if class_name != "java/lang/String" {
                continue;
            }

            // Check if the field has a ConstantValue attribute
            let constant_value_index = field.attributes().iter().find_map(|attr| {
                if let Attribute::ConstantValue {
                    constant_value_index,
                    ..
                } = attr
                {
                    Some(*constant_value_index)
                } else {
                    None
                }
            });

            let Some(constant_value_index) = constant_value_index else {
                continue;
            };

            // Get the string value from the constant pool
            let Ok(string_value) = constant_pool.try_get_string(constant_value_index) else {
                continue;
            };

            // Create a Java String object using the string pool for interning
            let vm = self.vm()?;
            let string_object = vm.string_pool().intern_java_str(self, string_value).await?;

            // Set the static field value
            class.set_static_value_unchecked(field.name(), string_object)?;
        }

        Ok(())
    }

    /// Register a class.
    ///
    /// # Errors
    ///
    /// if the class cannot be registered
    pub(crate) async fn register_class(&self, class: Arc<Class>) -> Result<()> {
        debug!("register class: {class}");
        if let Some(loader) = class.class_loader()? {
            loader.register(class).await?;
            return Ok(());
        }
        let vm = self.vm()?;
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.read().await;
        class_loader.register(class).await?;
        Ok(())
    }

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
        boundary.completed = true;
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

    async fn dispatch_method(
        &self,
        call: MethodCall,
        caller: Option<&mut FrameState>,
    ) -> Result<DispatchResult> {
        #[cfg(not(target_family = "wasm"))]
        crate::native_stack::check_entry()?;
        let arguments = call.parameters.as_values(caller.as_deref())?;
        let scoped_access = {
            let vm = self.vm()?;
            Self::begin_scoped_access(&vm, &call.method, &arguments)
        };
        let monitor_guard = match self
            .acquire_sync_monitor(&call.class, &call.method, &arguments)
            .await
        {
            Ok(guard) => guard,
            Err(error) => {
                drop(arguments);
                if matches!(error, crate::Error::ContinuationPreempt { .. })
                    && let Some(caller_state) = caller
                {
                    match call.parameters {
                        CallParameters::Owned(values) | CallParameters::Polymorphic(values, _) => {
                            for value in values {
                                caller_state.stack.push(value)?;
                            }
                        }
                        CallParameters::Stack(_) => {}
                    }
                }
                return Err(error);
            }
        };
        drop(arguments);

        self.dispatch_ordinary_method(call, caller, monitor_guard, scoped_access)
            .await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Method dispatch handles intrinsic, JIT, native, and interpreted frames uniformly"
    )]
    async fn dispatch_ordinary_method(
        &self,
        call: MethodCall,
        caller: Option<&mut FrameState>,
        mut monitor_guard: MonitorGuard,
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

        if let Some(rust_method) = rust_method {
            let Some(thread) = self.thread.upgrade() else {
                return Err(InternalError("Call stack is not available".to_string()));
            };
            let parameters = parameters.into_parameters(caller)?;
            #[cfg(feature = "execution-profile")]
            vm.execution_recorder.intrinsic(&class, &method);
            drop(vm);
            let result = match rust_method {
                IntrinsicMethod::Sync(function) => function(thread, parameters),
                IntrinsicMethod::Async(function) => function(thread, parameters).await,
            };
            let monitor_result = monitor_guard.release();
            let result = match monitor_result {
                Ok(()) => result,
                Err(error) => Err(error),
            };
            Self::debug_result(&class, &method, &result);
            return result.map(DispatchResult::Completed);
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
                stack.push_jit(frame, has_return_type, monitor_guard)?;
            }
            let arguments = parameters.as_values(caller.as_deref())?;
            #[cfg(feature = "execution-profile")]
            vm.execution_recorder.compiled(&class, &method);
            let result =
                crate::fast_jit::execute_fast(&fast_method, &arguments, gc, &vm, &thread).await;
            drop(arguments);
            self.pop_frame()?;
            if let CallParameters::Stack(count) = parameters {
                let caller = caller.ok_or_else(|| {
                    InternalError("Missing caller for stack arguments".to_owned())
                })?;
                drop(caller.stack.drain_values(count)?);
            }
            Self::debug_result(&class, &method, &result);
            return result.map(DispatchResult::Completed);
        }

        if method.is_native() {
            return Err(UnsatisfiedLinkError(
                ["'", class_name, ".", method_name, method_descriptor, "'"].concat(),
            )
            .into());
        }

        let debug_active = !self.debug_exempt && vm.is_debug_active();
        let pop_frame_args = if debug_active {
            parameters
                .as_values(caller.as_deref())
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
            let deferred = parameters.initialize(&mut state, &class, &method, caller)?;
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

    fn pop_frame(&self) -> Result<bool> {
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
    fn run_sync_interpreter(&self, vm: &VM, base_depth: usize) -> Result<InterpreterExit> {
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
            let entry = stack
                .entries
                .last_mut()
                .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
            let state = entry.state.as_mut().ok_or_else(|| {
                InternalError("Interpreter frame state is already in use".to_owned())
            })?;
            let boundary = entry.frame.execute_sync_batch_with_budget(
                &mut budget,
                state,
                &mut remaining,
                debug,
            )?;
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
                    if debug || debug_active || entry.monitor.is_held() {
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
                    if debug || debug_active || entry.monitor.is_held() {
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
    async fn run_interpreter(&self, base_depth: usize) -> Result<Option<Value>> {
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
                    match self.dispatch_method(call, Some(&mut active.state)).await {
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

    async fn propagate_error(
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
                    value.truncate(97);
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

    /// Print the stack trace. Used for debugging.
    #[expect(
        clippy::print_stderr,
        reason = "diagnostic stack trace printer writes to stderr"
    )]
    pub(crate) async fn print_stack_trace(&self) {
        let name = self.name().await;
        eprintln!("Thread: {name}");
        let stack = self.stack.read();
        for entry in stack.entries.iter().rev() {
            let frame = &entry.frame;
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

    /// Returns the number of call frames currently on this thread's stack.
    pub(crate) fn debug_frame_count(&self) -> usize {
        self.stack.read().entries.len()
    }

    /// Returns `(stack_depth, method_ptr, bci, line_number)` for the top frame (or zeros if empty).
    pub(crate) fn debug_top_location(&self) -> (usize, usize, usize, usize) {
        let stack = self.stack.read();
        let depth = stack.entries.len();
        let Some(top) = stack.entries.last() else {
            return (0, 0, 0, 0);
        };
        let bci = top.frame.program_counter();
        let method = top.frame.method();
        let line = method.line_number(bci);
        let method_ptr = Arc::as_ptr(method) as usize;
        (depth, method_ptr, bci, line)
    }

    /// Reads local variable `slot` from frame `depth` (0 = top frame) for JVMTI/JDWP inspection.
    pub(crate) fn debug_get_local(
        &self,
        depth: usize,
        slot: usize,
    ) -> crate::jvmti::JvmtiResult<Value> {
        let stack = self.stack.read();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        let state = entry
            .state
            .as_ref()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        state
            .locals
            .get(slot)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)
    }

    /// Writes `value` into local variable `slot` of frame `depth` (0 = top frame) for JVMTI/JDWP.
    pub(crate) fn debug_set_local(
        &self,
        depth: usize,
        slot: usize,
        value: Value,
    ) -> crate::jvmti::JvmtiResult<()> {
        let mut stack = self.stack.write();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get_mut(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        let state = entry
            .state
            .as_mut()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        let is_wide = matches!(value, Value::Long(_) | Value::Double(_));
        if state.locals.get(slot).is_err() {
            return Err(crate::jvmti::JvmtiError::InvalidSlot);
        }
        if is_wide && state.locals.get(slot + 1).is_err() {
            return Err(crate::jvmti::JvmtiError::InvalidSlot);
        }
        state
            .locals
            .set(slot, value)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)?;
        if is_wide {
            let _ = state.locals.set(slot + 1, Value::Unused);
        }
        Ok(())
    }

    /// Reads the `this` object (local slot 0) for non-static frame `depth` (0 = top frame).
    pub(crate) fn debug_get_this(&self, depth: usize) -> crate::jvmti::JvmtiResult<Value> {
        let stack = self.stack.read();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        if entry.frame.method().is_static() || entry.frame.method().is_native() {
            return Ok(Value::Object(None));
        }
        let state = entry
            .state
            .as_ref()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        state
            .locals
            .get(0)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)
    }

    /// Scans the active call stack to locate the first exception handler catching `throwable`,
    /// without mutating frame state or invoking Java code.
    pub(crate) fn find_catch_location(
        &self,
        _current_frame: &Frame,
        throwable: &Value,
    ) -> Option<crate::jvmti::JvmtiLocation> {
        let throwable_class = throwable.as_object_ref().ok()?.class().clone();
        let frames = self.frames().ok()?;
        for frame in frames.iter().rev() {
            let exception_table = frame.method().exception_table();
            if exception_table.is_empty() {
                continue;
            }
            let Ok(pc) = u16::try_from(frame.program_counter()) else {
                continue;
            };
            let cp = frame.constant_pool();
            for entry in exception_table {
                if !entry.range_pc.contains(&pc) {
                    continue;
                }
                let matches_type = if entry.catch_type == 0 {
                    true
                } else if let Ok(catch_name) = cp.try_get_class(entry.catch_type) {
                    let mut cur = Some(throwable_class.clone());
                    let mut found = false;
                    while let Some(cls) = cur {
                        if cls.java_name() == catch_name {
                            found = true;
                            break;
                        }
                        cur = cls.parent().ok().flatten();
                    }
                    found
                } else {
                    false
                };
                if matches_type {
                    return Some(crate::jvmti::JvmtiLocation {
                        class: frame.class().clone(),
                        method: frame.method().clone(),
                        bci: usize::from(entry.handler_pc),
                    });
                }
            }
        }
        None
    }

    /// Evaluates suspension, breakpoints, and single-stepping before executing the next bytecode.
    async fn debug_before_instruction(&self, base_depth: usize) -> Result<DebugStepOutcome> {
        let jvmti = self.vm()?.jvmti_manager().clone();
        let thread_state = jvmti.thread_state(self.id);

        // 1. Service any existing suspension or queued debugger action first.
        match self.service_debug_suspend(&jvmti, base_depth).await? {
            DebugStepOutcome::Continue => {}
            outcome => return Ok(outcome),
        }

        // If a watchpoint just yielded before executing the watched instruction, do not re-fire
        // breakpoints or single-step at the same PC before letting the instruction execute.
        if thread_state.is_skip_watch_once() {
            return Ok(DebugStepOutcome::Continue);
        }

        let top_info = {
            let stack = self.stack.read();
            let depth = stack.entries.len();
            stack.entries.last().map(|entry| {
                let class = entry.frame.class().clone();
                let method = entry.frame.method().clone();
                let bci = entry.frame.program_counter();
                (depth, class, method, bci)
            })
        };

        let Some((stack_depth, class, method, bci)) = top_info else {
            return Ok(DebugStepOutcome::Continue);
        };

        // 2. Check bytecode breakpoint at (class, method, bci).
        if jvmti.has_breakpoint_at(&class, &method, bci) {
            jvmti.fire_event(&crate::jvmti::JvmtiEventData::Breakpoint {
                thread_id: self.id,
                location: crate::jvmti::JvmtiLocation {
                    class: class.clone(),
                    method: method.clone(),
                    bci,
                },
            });
        }

        // 3. Check single-stepping for this thread (unless a breakpoint already suspended it).
        if !thread_state.should_suspend() && jvmti.has_single_step() {
            let line = method.line_number(bci);
            let method_ptr = Arc::as_ptr(&method) as usize;
            if thread_state.check_step(stack_depth, method_ptr, bci, line) {
                jvmti.fire_event(&crate::jvmti::JvmtiEventData::SingleStep {
                    thread_id: self.id,
                    location: crate::jvmti::JvmtiLocation { class, method, bci },
                });
            }
        }

        // 4. If a Breakpoint or SingleStep event suspended this thread, park BEFORE executing
        //    the instruction at `bci`. Upon resume, return `Continue` so the instruction executes.
        self.service_debug_suspend(&jvmti, base_depth).await
    }

    /// Parks this thread while suspended, servicing `InvokeMethod` / `NewInstance` /
    /// `ForceEarlyReturn` / `PopFrames` / `AsyncStop` actions cleanly.
    async fn service_debug_suspend(
        &self,
        jvmti: &Arc<crate::jvmti::JvmtiManager>,
        _base_depth: usize,
    ) -> Result<DebugStepOutcome> {
        struct ParkedGuard<'a>(&'a crate::jvmti::ThreadDebugState);
        impl Drop for ParkedGuard<'_> {
            fn drop(&mut self) {
                self.0.set_parked(false);
            }
        }

        struct InvokeDepthGuard<'a>(&'a crate::jvmti::ThreadDebugState);
        impl Drop for InvokeDepthGuard<'_> {
            fn drop(&mut self) {
                self.0.exit_invoke();
            }
        }

        let state = jvmti.thread_state(self.id);
        if !state.should_suspend() && !state.has_pending_action() {
            return Ok(DebugStepOutcome::Continue);
        }

        let _parked_guard = ParkedGuard(&state);

        loop {
            if let Some(code) = self.vm().ok().and_then(|vm| vm.exit_code()) {
                return Err(crate::Error::Exit(code));
            }
            if jvmti.is_shutting_down() {
                return Ok(DebugStepOutcome::Continue);
            }

            while let Some(action) = state.pop_action() {
                match action {
                    crate::jvmti::PendingThreadAction::AsyncStop(throwable) => {
                        return Ok(DebugStepOutcome::Throw(throwable));
                    }
                    crate::jvmti::PendingThreadAction::ForceEarlyReturn(value) => {
                        return Ok(DebugStepOutcome::ForceEarlyReturn(value));
                    }
                    crate::jvmti::PendingThreadAction::PopFrames(count) => {
                        return Ok(DebugStepOutcome::PopFrames(count));
                    }
                    crate::jvmti::PendingThreadAction::Invoke(request) => {
                        state.set_parked(false);
                        let resumed_others = if request.single_threaded {
                            Vec::new()
                        } else {
                            let all_ids: Vec<u64> = {
                                let vm = self.vm()?;
                                vm.thread_handles().read().await.keys().copied().collect()
                            };
                            let mut resumed = Vec::new();
                            for tid in all_ids {
                                if tid != self.id
                                    && let Some(other) = jvmti.try_thread_state(tid)
                                    && other.decrement_suspend() > 0
                                {
                                    resumed.push(tid);
                                }
                            }
                            resumed
                        };

                        let response = {
                            state.enter_invoke();
                            let _invoke_guard = InvokeDepthGuard(&state);
                            match Box::pin(self.execute(
                                &request.class,
                                &request.method,
                                &request.arguments,
                            ))
                            .await
                            {
                                Ok(val) => Ok(val),
                                Err(crate::Error::Throwable(exc)) => {
                                    Err(crate::jvmti::SuspendedInvokeError::Exception(exc))
                                }
                                Err(err) => Err(crate::jvmti::SuspendedInvokeError::Internal(
                                    err.to_string(),
                                )),
                            }
                        };

                        for tid in resumed_others {
                            jvmti.thread_state(tid).increment_suspend();
                        }
                        let _ = request.reply.send(response);
                    }
                }
            }

            if !state.should_suspend() {
                return Ok(DebugStepOutcome::Continue);
            }

            state.set_parked(true);
            let notified = state.wake_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !state.should_suspend()
                || state.has_pending_action()
                || jvmti.is_shutting_down()
                || self.vm().ok().and_then(|vm| vm.exit_code()).is_some()
            {
                continue;
            }
            notified.await;
        }
    }

    /// Parks this thread while suspended outside the interpreter bytecode loop (e.g. at `VMStart`,
    /// `ClassPrepare`, or `Exception` boundaries).
    pub(crate) async fn service_debug_suspend_simple(&self) -> Result<()> {
        if self.debug_exempt {
            return Ok(());
        }
        let jvmti = {
            let Ok(vm) = self.vm() else {
                return Ok(());
            };
            if !vm.is_debug_active() {
                return Ok(());
            }
            vm.jvmti_manager().clone()
        };
        match self.service_debug_suspend(&jvmti, 0).await? {
            DebugStepOutcome::Continue
            | DebugStepOutcome::ForceEarlyReturn(_)
            | DebugStepOutcome::PopFrames(_) => Ok(()),
            DebugStepOutcome::Throw(throwable) => Err(crate::Error::Throwable(throwable)),
        }
    }

    /// Pops `count` interpreted frames above `base_depth` and restores the invoking call's
    /// arguments onto the caller's operand stack so execution re-enters the popped method.
    fn debug_pop_frames_for_reinvoke(&self, base_depth: usize, count: usize) -> Result<()> {
        let mut saved_args = None;
        for _ in 0..count {
            let mut stack = self.stack.write();
            if stack.entries.len() <= base_depth + 1 {
                break;
            }
            let Some(StackEntry {
                frame,
                state,
                mut monitor,
                pop_frame_args,
                ..
            }) = stack.pop()
            else {
                break;
            };
            saved_args = pop_frame_args;
            stack.recycle(frame, state);
            drop(stack);
            let _ = monitor.release();
        }

        if let Some(args) = saved_args {
            let mut stack = self.stack.write();
            if let Some(caller) = stack.entries.last_mut()
                && let Some(state) = caller.state.as_mut()
            {
                for arg in args {
                    state.stack.push(arg)?;
                }
            }
        }
        Ok(())
    }
}

/// Control-flow outcome returned by [`Thread::debug_before_instruction`].
enum DebugStepOutcome {
    Continue,
    ForceEarlyReturn(Option<Value>),
    PopFrames(usize),
    Throw(Value),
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

    fn name(&self) -> ristretto_types::BoxFuture<'_, String> {
        Box::pin(async move { Self::name(self).await })
    }

    fn set_name<'a>(&'a self, name: &'a str) -> ristretto_types::BoxFuture<'a, ()> {
        Box::pin(async move { Self::set_name(self, name).await })
    }

    fn java_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::java_object(self).await })
    }

    fn set_java_object(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_java_object(self, value).await })
    }

    fn carrier_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::carrier_object(self).await })
    }

    fn set_current_thread(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_current_thread(self, value).await })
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

    fn interrupt(&self) {
        Self::interrupt(self);
    }

    fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        Self::is_interrupted(self, clear_interrupt)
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
            let total = stack.entries.len();
            for (idx, entry) in stack.entries.iter().enumerate() {
                if let Some((monitor_id, obj)) = entry.monitor.monitor_info() {
                    let depth =
                        i32::try_from(total.saturating_sub(1).saturating_sub(idx)).unwrap_or(-1);
                    result.push((monitor_id, obj, depth));
                }
            }
        }
        result.extend(self.explicit_monitors.snapshot_held());
        result
    }
}

#[cfg(all(test, any(not(target_family = "wasm"), target_os = "wasi")))]
#[path = "synchronized_method_tests.rs"]
mod synchronized_method_tests;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::ConfigurationBuilder;
    use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_classloader::ClassPath;
    use ristretto_gc::GarbageCollector;
    use std::path::PathBuf;

    #[test]
    fn test_instruction_yield_count_is_thread_based() {
        let thread = Thread::new(&Weak::new(), 1);
        let other_thread = Thread::new(&Weak::new(), 2);

        for _ in 1..INSTRUCTION_YIELD_COUNT {
            assert!(!thread.record_instruction());
        }
        assert!(thread.record_instruction());

        assert!(!other_thread.record_instruction());
        assert!(!thread.record_instruction());
    }

    #[test]
    fn test_instruction_budget_matches_individual_accounting() {
        for start in [0, 4093, 4095, u32::MAX - 2] {
            let actual = Thread::new(&Weak::new(), 1);
            let reference = Thread::new(&Weak::new(), 2);
            actual
                .instruction_yield_count
                .store(start, Ordering::Relaxed);
            reference
                .instruction_yield_count
                .store(start, Ordering::Relaxed);
            for size in [0, 1, 17, 256, 9, 4096, 256, 4096] {
                {
                    let mut budget = actual.instruction_budget();
                    for _ in 0..size {
                        let should_yield = budget.record();
                        assert_eq!(should_yield, reference.record_instruction());
                        if should_yield {
                            break;
                        }
                    }
                }
                assert_eq!(actual.instruction_count(), reference.instruction_count());
            }
        }
    }

    #[tokio::test]
    async fn test_interrupt() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");

        assert!(!thread.is_interrupted(false));
        thread.interrupt();
        assert!(thread.is_interrupted(false));

        // Clear the interrupt flag
        assert!(thread.is_interrupted(true));
        assert!(!thread.is_interrupted(false));
        Ok(())
    }

    #[tokio::test]
    async fn test_park() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let start_time = std::time::Instant::now();
        thread.park(false, 100_000_000).await?;
        let elapsed_time = start_time.elapsed();
        assert!(elapsed_time >= Duration::from_millis(100));
        Ok(())
    }

    #[tokio::test]
    async fn test_park_interrupted() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        thread.interrupt();
        let mut park = std::pin::pin!(thread.park(false, 100_000_000));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        // An interrupted park must complete without yielding, regardless of scheduler delays.
        let std::task::Poll::Ready(result) = park.as_mut().poll(&mut context) else {
            panic!("interrupted park should return immediately");
        };
        result?;
        assert!(thread.is_interrupted(false));
        Ok(())
    }

    #[tokio::test]
    async fn test_unpark() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        thread.unpark();
        Ok(())
    }

    fn classes_jar_path() -> PathBuf {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        cargo_manifest
            .join("../")
            .join("classes")
            .join("classes.jar")
    }

    fn classes_jar_class_path() -> ClassPath {
        let classes_jar_path = classes_jar_path();
        ClassPath::from(&[classes_jar_path])
    }

    async fn test_vm() -> Result<Arc<VM>> {
        let class_path = classes_jar_class_path();
        let configuration = ConfigurationBuilder::new()
            .class_path(class_path.clone())
            .build()?;
        VM::new(configuration).await
    }

    async fn interpreted_test_thread() -> Result<(Arc<VM>, Arc<Thread>)> {
        let gc_configuration = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
        let garbage_collector = GarbageCollector::with_config(gc_configuration);
        let configuration = ConfigurationBuilder::new()
            .interpreted(true)
            .verify_mode(VerifyMode::None)
            .garbage_collector(garbage_collector)
            .build()?;
        let vm = VM::new(configuration).await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);
        Ok((vm, thread))
    }

    #[expect(clippy::too_many_lines)]
    async fn recursive_test_class(thread: &Arc<Thread>) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::default();
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let this_class = constant_pool.add_class("InterpreterRecursionTest")?;
        let stack_overflow_error = constant_pool.add_class("java/lang/StackOverflowError")?;
        let arithmetic_exception = constant_pool.add_class("java/lang/ArithmeticException")?;
        let code_index = constant_pool.add_utf8("Code")?;
        let recurse_name_index = constant_pool.add_utf8("recurse")?;
        let recurse_descriptor_index = constant_pool.add_utf8("(I)I")?;
        let recurse_ref = constant_pool.add_method_ref(this_class, "recurse", "(I)I")?;
        let catch_name_index = constant_pool.add_utf8("catchOverflow")?;
        let catch_descriptor_index = constant_pool.add_utf8("()I")?;
        let catch_arithmetic_name_index = constant_pool.add_utf8("catchArithmetic")?;
        let oversized_name_index = constant_pool.add_utf8("oversized")?;
        let void_descriptor_index = constant_pool.add_utf8("()V")?;

        let recurse = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: recurse_name_index,
            descriptor_index: recurse_descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Ifeq(12),
                    Instruction::Iload_0,
                    Instruction::Iconst_1,
                    Instruction::Isub,
                    Instruction::Invokestatic(recurse_ref),
                    Instruction::Iconst_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                ],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let catch_overflow = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: catch_name_index,
            descriptor_index: catch_descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 1,
                max_locals: 0,
                code: vec![
                    Instruction::Sipush(1_000),
                    Instruction::Invokestatic(recurse_ref),
                    Instruction::Ireturn,
                    Instruction::Pop,
                    Instruction::Iconst_m1,
                    Instruction::Ireturn,
                ],
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 0..7,
                    handler_pc: 7,
                    catch_type: stack_overflow_error,
                }],
                attributes: Vec::new(),
            }],
        };
        let catch_arithmetic = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: catch_arithmetic_name_index,
            descriptor_index: catch_descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 2,
                max_locals: 0,
                code: vec![
                    Instruction::Iconst_1,
                    Instruction::Iconst_0,
                    Instruction::Idiv,
                    Instruction::Ireturn,
                    Instruction::Pop,
                    Instruction::Bipush(42),
                    Instruction::Ireturn,
                ],
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 0..4,
                    handler_pc: 4,
                    catch_type: arithmetic_exception,
                }],
                attributes: Vec::new(),
            }],
        };
        let oversized = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: oversized_name_index,
            descriptor_index: void_descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 128,
                max_locals: 0,
                code: vec![Instruction::Return],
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
                methods: vec![recurse, catch_overflow, catch_arithmetic, oversized],
                ..Default::default()
            },
        )?;
        thread.register_class(class.clone()).await?;
        Ok(class)
    }

    #[tokio::test]
    async fn test_configured_java_stack_limit() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .interpreted(true)
            .max_java_stack_size(16_384 * JAVA_STACK_SLOT_SIZE + 3)
            .build()?;
        let vm = VM::new(configuration).await?;
        let thread = Thread::new(&Arc::downgrade(&vm), 1);

        assert_eq!(16_384, thread.stack.read().max_slots);
        Ok(())
    }

    #[tokio::test]
    async fn test_batch_stops_at_call() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
        let mut state = FrameState::default();
        state.reset(&class, &method, [Value::Int(10)])?;

        assert_eq!(
            ExecutionResult::Call(MethodCall {
                intrinsic: crate::frame::IntrinsicBinding::Unresolved,
                class,
                method,
                parameters: vec![Value::Int(9)].into(),
                has_return_type: true,
            }),
            frame.execute_batch(&thread, &mut state).await?
        );
        assert_eq!(7, frame.program_counter());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_synchronous_trampoline_crosses_calls_and_returns() -> Result<()> {
        let (vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        // Resolve the self-call and initialize its class through the ordinary slow path.
        assert_eq!(
            Some(Value::Int(1)),
            thread.execute(&class, &method, &[Value::Int(1)]).await?
        );
        let call = MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Unresolved,
            class,
            method,
            parameters: vec![Value::Int(3)].into(),
            has_return_type: false,
        };
        thread.stack.write().push_interpreted(&thread, &vm, call)?;
        let count = thread.instruction_count();
        assert!(matches!(
            thread.run_sync_interpreter(&vm, 0)?,
            InterpreterExit::Completed(Some(Value::Int(3)))
        ));
        // Nine bytecodes per recursive frame and four in the base case, with no replay.
        assert_eq!(31, thread.instruction_count().wrapping_sub(count));
        assert!(thread.frames()?.is_empty());
        assert_eq!(0, thread.stack.read().used_slots);
        #[cfg(feature = "execution-profile")]
        {
            let profile = vm.execution_profile();
            let method = profile
                .methods
                .iter()
                .find(|m| m.class == "InterpreterRecursionTest" && m.name == "recurse")
                .expect("recursive method coverage");
            assert_eq!(
                method.interpreter_entries, 6,
                "both dispatch and fast frame pushes must count"
            );
            assert_eq!(method.compiled_entries, 0);
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_interpreted_target_cache_preserves_intrinsics_and_synchronization() -> Result<()>
    {
        let (vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        let mut call = MethodCall {
            intrinsic: crate::frame::IntrinsicBinding::Unresolved,
            class,
            method,
            parameters: vec![Value::Int(0)].into(),
            has_return_type: true,
        };
        let mut stack = JavaStack::new(64);
        assert!(stack.can_push_interpreted(&vm, &call));
        assert!(stack.can_push_interpreted(&vm, &call));
        call.intrinsic = crate::frame::IntrinsicBinding::Resolved(None);
        assert!(stack.can_push_interpreted(&vm, &call));
        let mut definition = call.method.definition().clone();
        definition.access_flags |= MethodAccessFlags::SYNCHRONIZED;
        call.method = Arc::new(Method::new_synthetic(
            definition,
            "recurse".to_owned(),
            "(I)I".to_owned(),
            call.method.parameters().clone(),
            call.method.return_type().cloned(),
        ));
        assert!(!stack.can_push_interpreted(&vm, &call));
        call.intrinsic = crate::frame::IntrinsicBinding::Unresolved;

        call.class = thread.class("java/lang/Object").await?;
        let original = call.class.try_get_method("hashCode", "()I")?;
        let mut definition = original.definition().clone();
        // Even a Java method with bytecode can have an intrinsic implementation.
        definition.access_flags.remove(MethodAccessFlags::NATIVE);
        call.method = Arc::new(Method::new_synthetic(
            definition,
            "hashCode".to_owned(),
            "()I".to_owned(),
            original.parameters().clone(),
            original.return_type().cloned(),
        ));
        assert!(!stack.can_push_interpreted(&vm, &call));
        assert!(!stack.can_push_interpreted(&vm, &call));
        call.intrinsic = crate::frame::IntrinsicBinding::Resolved(
            vm.method_registry()
                .method(call.class.name(), "hashCode", "()I")
                .copied(),
        );
        assert!(!stack.can_push_interpreted(&vm, &call));
        Ok(())
    }

    #[tokio::test]
    async fn test_deep_interpreted_recursion_uses_java_stack() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        let (stack_pointer, stack_capacity) = {
            let stack = thread.stack.read();
            (stack.entries.as_ptr(), stack.entries.capacity())
        };

        let result = thread
            .try_execute(&class, &method, &[Value::Int(4_000)])
            .await?;

        assert_eq!(Value::Int(4_000), result);
        assert!(thread.frames()?.is_empty());
        {
            let stack = thread.stack.read();
            assert_eq!(0, stack.used_slots);
            assert_eq!(stack_pointer, stack.entries.as_ptr());
            assert_eq!(stack_capacity, stack.entries.capacity());
        }

        let result = thread
            .try_execute(&class, &method, &[Value::Int(4_000)])
            .await?;

        assert_eq!(Value::Int(4_000), result);
        let stack = thread.stack.read();
        assert_eq!(0, stack.used_slots);
        assert_eq!(stack_pointer, stack.entries.as_ptr());
        assert_eq!(stack_capacity, stack.entries.capacity());
        Ok(())
    }

    #[tokio::test]
    async fn test_java_stack_overflow_is_catchable_and_cleans_up() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        thread.stack.write().max_slots = 64;
        let catch_method = class.try_get_method("catchOverflow", "()I")?;

        let result = thread
            .try_execute(&class, &catch_method, &[] as &[Value])
            .await?;

        assert_eq!(Value::Int(-1), result);
        assert!(thread.frames()?.is_empty());
        assert_eq!(0, thread.stack.read().used_slots);

        thread.stack.write().max_slots = DEFAULT_MAX_JAVA_STACK_SIZE / JAVA_STACK_SLOT_SIZE;
        let recurse = class.try_get_method("recurse", "(I)I")?;
        let result = thread
            .try_execute(&class, &recurse, &[Value::Int(10)])
            .await?;
        assert_eq!(Value::Int(10), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_implicit_exception_is_catchable_at_java_stack_limit() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("catchArithmetic", "()I")?;
        thread.stack.write().max_slots = Frame::stack_slots_for(&method)?;

        let result = thread.try_execute(&class, &method, &[] as &[Value]).await?;

        assert_eq!(Value::Int(42), result);
        assert!(thread.frames()?.is_empty());
        let stack = thread.stack.read();
        assert_eq!(0, stack.used_slots);
        assert_eq!(0, stack.overflow_reserve_depth);
        Ok(())
    }

    #[tokio::test]
    async fn test_oversized_frame_is_rejected_with_stack_overflow() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("oversized", "()V")?;
        thread.stack.write().max_slots = 64;

        let result = thread.execute(&class, &method, &[] as &[Value]).await;

        assert!(matches!(
            result,
            Err(crate::Error::JavaError(StackOverflowError(_)))
        ));
        assert!(thread.frames()?.is_empty());
        assert_eq!(0, thread.stack.read().used_slots);
        Ok(())
    }

    #[tokio::test]
    async fn test_frame_pool_preserves_snapshots_and_bounds_retained_storage() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        let other_method = class.try_get_method("catchArithmetic", "()I")?;
        let mut pool = JavaStack::new(8);
        let frame = pool.take_frame(&thread.thread, &class, &method);
        let pointer = Arc::as_ptr(&frame);
        let mut state = FrameState::default();
        state.reset(&class, &method, [Value::Int(99)])?;
        state.stack.push_int(17)?;
        let capacity = state.capacity();
        pool.recycle(frame, Some(state));
        assert_eq!(capacity, pool.pooled_slots);
        let mut state = pool.take_state();
        assert!(state.locals.is_empty());
        assert!(state.stack.is_empty());
        state.reset(&class, &method, [Value::Int(2)])?;
        assert_eq!(2, state.locals.get_int(0)?);
        assert_eq!(capacity, state.capacity());
        let frame = pool.take_frame(&thread.thread, &class, &other_method);
        assert_eq!(pointer, Arc::as_ptr(&frame));
        assert_eq!(0, frame.program_counter());
        let observer = frame.clone();
        pool.recycle(frame, Some(state));
        assert!(pool.free_frames.is_empty());
        let frame = pool.take_frame(&thread.thread, &class, &method);
        assert!(!Arc::ptr_eq(&observer, &frame));
        assert!(Arc::ptr_eq(observer.method(), &other_method));
        let weak = Arc::downgrade(&frame);
        pool.recycle(frame, None);
        assert!(pool.free_frames.is_empty());
        assert!(weak.upgrade().is_none());
        // A historical large method must not leave unbounded buffers in the pool.
        let oversized = FrameState {
            locals: crate::LocalVariables::with_max_size(2_048),
            ..FrameState::default()
        };
        pool.recycle(observer, Some(oversized));
        assert_eq!(capacity, pool.pooled_slots);
        assert!(pool.pooled_slots <= pool.max_slots + STACK_OVERFLOW_RESERVE_SLOTS);
        Ok(())
    }

    #[tokio::test]
    async fn test_cancelled_execution_restores_leased_state_and_reuses_stack() -> Result<()> {
        let (_vm, thread) = interpreted_test_thread().await?;
        let class = recursive_test_class(&thread).await?;
        let method = class.try_get_method("recurse", "(I)I")?;
        {
            let parameters = [Value::Int(4_000)];
            let mut execution = std::pin::pin!(thread.execute(&class, &method, &parameters));
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(execution.as_mut().poll(&mut context).is_pending());
            let stack = thread.stack.read();
            assert!(!stack.entries.is_empty());
            assert!(stack.entries.iter().any(|entry| entry.state.is_none()));
        }
        {
            let stack = thread.stack.read();
            assert!(stack.entries.is_empty());
            assert_eq!(0, stack.used_slots);
            assert!(!stack.free_states.is_empty());
            assert!(
                stack
                    .free_states
                    .iter()
                    .all(|state| state.locals.is_empty() && state.stack.is_empty())
            );
        }
        assert_eq!(
            Some(Value::Int(10)),
            thread.execute(&class, &method, &[Value::Int(10)]).await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_execution_boundary_releases_frame_monitor() -> Result<()> {
        let (_vm, thread, class) = crate::test::class().await?;
        let method = class.try_get_method("test", "()V")?;
        let frame = Arc::new(Frame::new(&Arc::downgrade(&thread), &class, &method));
        assert_eq!(1, frame.stack_slots()?);

        let monitor = Arc::new(ristretto_types::monitor::Monitor::new());
        monitor.acquire(thread.id()).await?;
        {
            let _boundary = ExecutionBoundary {
                thread: &thread,
                depth: 0,
                monitor_checkpoint: thread.explicit_monitors.checkpoint(),
                completed: false,
            };
            thread.stack.write().push(
                frame,
                FrameState::default(),
                false,
                MonitorGuard::held(1, monitor.clone(), thread.id(), Value::Object(None)),
                None,
                None,
            )?;
        }

        assert!(thread.frames()?.is_empty());
        tokio::time::timeout(Duration::from_secs(1), monitor.acquire(thread.id() + 1))
            .await
            .map_err(|error| InternalError(error.to_string()))??;
        monitor.release(thread.id() + 1)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_sync_and_async_intrinsic_dispatch_releases_monitor() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread.class("java/lang/Object").await?;
        let object = Value::from_object(vm.garbage_collector(), Object::new(class.clone())?);
        let monitor_id = {
            let Value::Object(Some(reference)) = &object else {
                return Err(InternalError("missing object".into()));
            };
            get_monitor_id(reference)
                .ok_or_else(|| InternalError("object monitor ID missing".to_owned()))?
        };
        let monitor = vm.monitor_registry().monitor(monitor_id);

        for (name, descriptor, arguments, asynchronous, succeeds) in [
            ("hashCode", "()I", vec![object.clone()], false, true),
            // The receiver acquires the monitor; the invalid trailing operand fails inside
            // the synchronous intrinsic, exercising cleanup after an intrinsic error.
            (
                "hashCode",
                "()I",
                vec![object.clone(), Value::Int(1)],
                false,
                false,
            ),
            ("notify", "()V", vec![object.clone()], false, true),
            (
                "getClass",
                "()Ljava/lang/Class;",
                vec![object.clone()],
                true,
                true,
            ),
            (
                "wait0",
                "(J)V",
                vec![object.clone(), Value::Long(1)],
                true,
                true,
            ),
            (
                "wait0",
                "(J)V",
                vec![object.clone(), Value::Long(-1)],
                true,
                false,
            ),
        ] {
            let intrinsic = vm.method_registry().method(class.name(), name, descriptor);
            assert_eq!(
                matches!(intrinsic, Some(IntrinsicMethod::Async(_))),
                asynchronous
            );
            assert!(intrinsic.is_some());
            let original = class.try_get_method(name, descriptor)?;
            let mut definition = original.definition().clone();
            definition.access_flags |= MethodAccessFlags::SYNCHRONIZED;
            let method = Arc::new(Method::new_synthetic(
                definition,
                name.to_owned(),
                descriptor.to_owned(),
                original.parameters().clone(),
                original.return_type().cloned(),
            ));
            let result = thread.execute(&class, &method, &arguments).await;
            assert_eq!(succeeds, result.is_ok(), "{name}: {result:?}");
            if succeeds {
                assert_eq!(descriptor.ends_with('V'), result?.is_none());
            }
            assert!(!monitor.is_owned_by(thread.id()));
            // Repeat through a cached binding with arguments transferred from the caller stack.
            let mut caller = FrameState::default();
            caller.stack.reset(arguments.len());
            for value in &arguments {
                caller.stack.push(value.clone())?;
            }
            let call = MethodCall {
                intrinsic: crate::frame::IntrinsicBinding::Resolved(intrinsic.copied()),
                class: class.clone(),
                method: method.clone(),
                parameters: CallParameters::Stack(arguments.len()),
                has_return_type: !descriptor.ends_with('V'),
            };
            let cached = thread.dispatch_method(call, Some(&mut caller)).await;
            assert_eq!(
                succeeds,
                cached.is_ok(),
                "cached {name}: {:?}",
                cached.as_ref().err()
            );
            assert!(caller.stack.is_empty());
            assert!(!monitor.is_owned_by(thread.id()));
            tokio::time::timeout(Duration::from_secs(1), monitor.acquire(thread.id() + 1))
                .await
                .map_err(|error| InternalError(error.to_string()))??;
            monitor.release(thread.id() + 1)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_hello_world_class() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("HelloWorld").await?;
        assert_eq!("HelloWorld", class.name());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_vm_drop_only() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        drop(thread);
        drop(vm);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_spawned_thread_keeps_vm_alive_through_termination() -> Result<()> {
        let (vm, _) = interpreted_test_thread().await?;
        let thread = vm.primordial_thread().await?;
        vm.wait_for_non_daemon_threads().await?;
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class("DelayedThread")?;
        let super_class = constant_pool.add_class("java/lang/Thread")?;
        let constructor = constant_pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
        let sleep = constant_pool.add_method_ref(super_class, "sleep", "(J)V")?;
        let delay = constant_pool.add_long(100)?;
        let descriptor = constant_pool.add_utf8("()V")?;
        let code_name = constant_pool.add_utf8("Code")?;
        let mut methods = Vec::new();
        for (name, code) in [
            (
                CONSTRUCTOR_NAME,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(constructor),
                    Instruction::Return,
                ],
            ),
            (
                "run",
                vec![
                    Instruction::Ldc2_w(delay),
                    Instruction::Invokestatic(sleep),
                    Instruction::Return,
                ],
            ),
        ] {
            methods.push(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: constant_pool.add_utf8(name)?,
                descriptor_index: descriptor,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 1,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            });
        }
        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool,
                this_class,
                super_class,
                methods,
                ..Default::default()
            },
        )?;
        thread.register_class(class).await?;
        let object = thread
            .object("DelayedThread", "", &[] as &[Value])
            .await
            .map_err(|error| InternalError(format!("construct delayed thread: {error}")))?;
        thread
            .invoke(
                "java/lang/Thread",
                "start0()V",
                std::slice::from_ref(&object),
            )
            .await
            .map_err(|error| InternalError(format!("start delayed thread: {error}")))?;
        let id = u64::try_from(object.as_object_ref()?.value("eetop")?.as_i64()?)?;
        let handle = vm
            .thread_handles()
            .get_mut(&id)
            .await
            .and_then(|mut handle| handle.join_handle.take())
            .ok_or_else(|| InternalError("Missing spawned thread handle".to_string()))?;
        let weak_vm = Arc::downgrade(&vm);
        drop(thread);
        drop(vm);
        // The last external VM owner is gone before run() finishes. Its task must
        // retain the heap through status updates and join notifications, then release it.
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .map_err(|error| InternalError(error.to_string()))?
            .map_err(|error| InternalError(error.to_string()))?;
        assert!(weak_vm.upgrade().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_primitive_class() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("int").await?;
        assert_eq!("int", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_class_inheritance() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let hash_map = thread.class("java/util/HashMap").await?;
        assert_eq!("java/util/HashMap", hash_map.name());

        let abstract_map = hash_map.parent()?.expect("HashMap parent");
        assert_eq!("java/util/AbstractMap", abstract_map.name());

        let object = abstract_map.parent()?.expect("AbstractMap parent");
        assert_eq!("java/lang/Object", object.name());
        assert!(object.parent()?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_loaded_class_assignability() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread.class("java.lang.Object").await?;
        let string = thread.class("java.lang.String").await?;
        let serializable = thread.class("java.io.Serializable").await?;
        let int_array = thread.class("[I").await?;
        let object_array = thread.class("[Ljava/lang/Object;").await?;
        let string_array = thread.class("[Ljava/lang/String;").await?;
        let object_matrix = thread.class("[[Ljava/lang/Object;").await?;

        for (target, source, expected) in [
            (&object, &object, true),
            (&object, &string, true),
            (&string, &object, false),
            (&string, &serializable, false),
            (&object, &serializable, true),
            (&object_array, &object, false),
            (&object, &int_array, true),
            (&int_array, &int_array, true),
            (&object, &object_array, true),
            (&object_array, &object_array, true),
            (&object_array, &int_array, false),
            (&int_array, &object_array, false),
            (&object_array, &string_array, true),
            (&string_array, &object_array, false),
            (&object_array, &object_matrix, true),
            (&object_matrix, &object_array, false),
        ] {
            assert_eq!(
                target.is_assignable_from(thread.as_ref(), source).await?,
                expected,
                "{}.isAssignableFrom({})",
                target.name(),
                source.name()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_new_object_integer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let object = thread.object("java/lang/Integer", "I", &[42]).await?;
        let value = object.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_print_stack_trace() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        thread.print_stack_trace().await;
        Ok(())
    }

    #[cfg(all(not(target_family = "wasm"), not(target_os = "solaris")))]
    #[test]
    fn test_execute_grows_native_stack_on_small_thread() -> Result<()> {
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| -> Result<()> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| InternalError(error.to_string()))?;
                let (_vm, thread, class, method) = runtime.block_on(async {
                    let (vm, thread) = interpreted_test_thread().await?;
                    let class = thread.class("java.lang.Integer").await?;
                    let method = class.try_get_method("valueOf", "(I)Ljava/lang/Integer;")?;
                    Ok::<_, crate::Error>((vm, thread, class, method))
                })?;
                // Run on a 384 KiB segment (below `NATIVE_STACK_RED_ZONE`); `InterpreterFuture`
                // must grow a fresh segment instead of throwing a spurious `StackOverflowError`.
                stacker::grow(384 * 1024, || {
                    let result =
                        runtime.block_on(thread.try_execute(&class, &method, &[Value::Int(42)]))?;
                    assert_eq!(42, result.as_i32()?);
                    Ok(())
                })
            })
            .map_err(|error| InternalError(error.to_string()))?
            .join()
            .map_err(|_| InternalError("small-stack test thread panicked".to_string()))?
    }

    #[tokio::test]
    async fn test_throwable_error_formatting_after_vm_drop() -> Result<()> {
        let error = {
            let configuration = ConfigurationBuilder::new().interpreted(true).build()?;
            let vm = VM::new(configuration).await?;
            let result = vm
                .invoke(
                    "java.lang.Integer",
                    "parseInt(Ljava/lang/String;)I",
                    &["not-a-number"],
                )
                .await;
            drop(vm);
            match result {
                Err(error @ crate::Error::Throwable(_)) => error,
                other => {
                    return Err(InternalError(format!(
                        "expected Throwable error, got {other:?}"
                    )));
                }
            }
        };
        let display = format!("{error}");
        let debug = format!("{error:?}");
        assert!(
            display.contains("Throwable"),
            "unexpected display: {display}"
        );
        assert!(debug.contains("Throwable"), "unexpected debug: {debug}");
        Ok(())
    }
}
