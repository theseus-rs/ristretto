mod dispatch;
pub(crate) mod fast_dispatch;
#[cfg(test)]
mod resolution_tests;
#[cfg(test)]
mod tests;

use crate::Error::InternalError;
use crate::field_ref_cache::FieldRefEntry;
use crate::flat_fast::AllocRefEntry;
use crate::instruction::{
    aastore, anewarray, athrow, checkcast, convert_error_to_throwable, getfield, getstatic,
    instanceof, invokedynamic, invokeinterface, invokespecial, invokestatic, invokevirtual,
    monitorenter, monitorexit, multianewarray, new, newarray, process_throwable, putfield,
    putstatic,
};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::MethodRefEntry;
use crate::reference_cache::ClassReferences;
use crate::{LocalVariables, OperandStack, Result, Thread};
use ristretto_classfile::CONSTRUCTOR_NAME;
use ristretto_classfile::attributes::Instruction;
use ristretto_classloader::{Class, GcObject, Method, Value};
use ristretto_gc::{GarbageCollector, ObjectHeader};
use ristretto_types::JavaError::StackOverflowError;
use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tracing::{Level, debug, event_enabled};

/// Maximum number of bytecodes executed in one interpreter batch.
pub(crate) const INSTRUCTION_BATCH_SIZE: usize = 256;

/// Whether a call target has already been bound to its VM's intrinsic registry.
#[derive(Clone, Copy, Default)]
pub(crate) enum IntrinsicBinding {
    /// Host calls and other uncached paths still require a lookup.
    #[default]
    Unresolved,
    /// Cached implementation or a cached miss for the actual target.
    Resolved(Option<crate::intrinsic_methods::BoundIntrinsic>),
}

impl std::fmt::Debug for IntrinsicBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unresolved => f.write_str("Unresolved"),
            Self::Resolved(None) => f.write_str("Resolved(None)"),
            Self::Resolved(Some(bound)) => write!(f, "Resolved(Some({bound:?}))"),
        }
    }
}

/// A resolved Java method invocation that the thread trampoline must dispatch.
#[derive(Debug)]
pub(crate) struct MethodCall {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    /// Intrinsic selected for this VM and actual dispatch target.
    pub(crate) intrinsic: IntrinsicBinding,
    pub(crate) parameters: CallParameters,
    pub(crate) has_return_type: bool,
}

impl PartialEq for MethodCall {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.class, &other.class)
            && Arc::ptr_eq(&self.method, &other.method)
            && self.parameters == other.parameters
            && self.has_return_type == other.has_return_type
    }
}

/// Represents the result of executing a JVM bytecode instruction.
///
/// # Overview
///
/// Frame execution returns this enum at control-flow boundaries. Ordinary synchronous opcode
/// handlers return `Result<()>`; dispatch advances them directly without constructing this enum.
///
/// # Variants
///
/// - `Return(Option<Value>)`: Indicates that the method execution should terminate and return the
///   specified value (if any) to the caller. Methods with a void return type use `Return(None)`.
///
/// - `Continue`: Indicates that execution should continue with the next instruction (increments
///   the program counter by the encoded instruction length).
///
/// # Usage
///
/// The VM's execution loop uses this enum to determine whether to proceed to the next instruction,
/// jump to a different instruction, or return from the current method.
#[derive(Debug, PartialEq)]
pub(crate) enum ExecutionResult {
    Return(Option<Value>),
    Continue,
    /// The already-executed opcode selected this decoded cursor; do not advance it again.
    ContinueAtInstruction(usize),
    Call(MethodCall),
}

/// Async work is represented as bytecode data; no future is allocated by dispatch.
#[derive(Debug)]
pub(crate) enum InstructionResult {
    Sync(ExecutionResult),
    Async(Instruction),
}

/// Synchronous dispatch crosses into the async interpreter only at these boundaries.
#[derive(Debug)]
pub(crate) enum BatchExit {
    Complete(ExecutionResult),
    /// Zero-refcount return from an unpinned sync frame directly to its sync caller.
    ReturnFrame(FrameValue),
    Async(Instruction),
    Yield,
    Fault(crate::Error),
}

/// A frame is created each time a method is invoked in the JVM.
///
/// # Overview
/// A frame stores data and partial results, performs dynamic linking, returns method values, and
/// dispatches exceptions. Each frame has its own array of local variables, its own operand stack,
/// and a reference to the runtime constant pool of the class of the current method.
///
/// # Fields
/// - `thread`: A weak reference to the thread that owns this frame
/// - `class`: Reference to the class that contains the method being executed
/// - `method`: Reference to the method being executed
/// - `instruction_index`: Internal execution cursor; public program counters are byte offsets
///
/// # Execution Model
/// When a method is invoked, a new frame is created and pushed onto the JVM stack of the invoking
/// thread. When the method completes (normally or abruptly), the frame is popped, and the invoker's
/// frame becomes the current frame.
///
/// # Stack Effects
/// The frame maintains two key data structures:
/// - Local Variables: Used to pass parameters to methods and store local variables
/// - Operand Stack: Used for storing intermediate computation results
///
/// # References
///
/// - [JVMS §2.6](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.6)
#[derive(Debug)]
pub struct Frame {
    thread: Weak<Thread>,
    class: Arc<Class>,
    method: Arc<Method>,
    class_file_ptr: usize,
    freeze_final_fields: bool,
    instruction_index: AtomicUsize,
    invalid_program_counter: AtomicUsize,
    method_refs: OnceLock<Arc<ClassReferences<MethodRefEntry>>>,
    field_refs: OnceLock<Arc<ClassReferences<FieldRefEntry>>>,
    alloc_refs: OnceLock<Arc<ClassReferences<AllocRefEntry>>>,
    allocation_class: OnceLock<(u16, Arc<Class>)>,
}

#[derive(Debug)]
pub(crate) struct FrameState {
    pub(crate) locals: LocalVariables,
    pub(crate) stack: OperandStack,
}

impl Default for FrameState {
    fn default() -> Self {
        Self {
            locals: LocalVariables::with_max_size(0),
            stack: OperandStack::with_max_size(0),
        }
    }
}

pub(crate) type PinnedFrameRoots = (Option<Vec<Option<GcObject>>>, Option<Vec<Option<GcObject>>>);

impl FrameState {
    #[inline]
    pub(crate) fn unpin_for_sync(&mut self, gc: &Arc<GarbageCollector>) -> PinnedFrameRoots {
        (
            self.locals.unpin_for_sync(gc),
            self.stack.unpin_for_sync(gc),
        )
    }

    #[inline]
    pub(crate) fn pin(&mut self, gc: &Arc<GarbageCollector>) {
        self.locals.pin(gc);
        self.stack.pin(gc);
    }

    #[inline]
    pub(crate) fn take_pinned(&mut self) -> PinnedFrameRoots {
        (self.locals.take_pinned(), self.stack.take_pinned())
    }

    #[inline]
    pub(crate) fn visit_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        self.locals.visit_roots(visitor);
        self.stack.visit_roots(visitor);
    }

    #[inline]
    pub(crate) fn reset(
        &mut self,
        class: &Class,
        method: &Method,
        parameters: impl IntoIterator<Item = Value>,
    ) -> Result<()> {
        self.stack.reset(method.max_stack());
        let slots = self.locals.reset(parameters, method.max_locals());
        if slots > method.max_locals() {
            return Err(InternalError(format!(
                "Method parameters require {slots} local-variable slots, but {}.{}{} declares {}",
                class.name(),
                method.name(),
                method.descriptor(),
                method.max_locals()
            )));
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn reset_frame_values(
        &mut self,
        class: &Class,
        method: &Method,
        parameters: impl IntoIterator<Item = FrameValue>,
    ) -> Result<()> {
        self.stack.reset(method.max_stack());
        let slots = self
            .locals
            .reset_frame_values(parameters, method.max_locals());
        if slots > method.max_locals() {
            return Err(InternalError(format!(
                "Method parameters require {slots} local-variable slots, but {}.{}{} declares {}",
                class.name(),
                method.name(),
                method.descriptor(),
                method.max_locals()
            )));
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.locals.clear();
        self.stack.clear();
    }

    pub(crate) fn capacity(&self) -> usize {
        self.locals.capacity() + self.stack.capacity()
    }
}

/// Caller signature metadata attached to a signature-polymorphic invocation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PolymorphicSite {
    /// Materialized `java.lang.invoke.MethodType` (used by `MethodHandle.invoke*`).
    MethodType(Value),
    /// Pre-resolved call-site classes (used by `VarHandle.*` to avoid loading `MethodType`).
    Signature(Arc<ristretto_types::CallSiteSignature>),
}

/// Cached calls leave arguments on the caller's stack until the dispatch boundary.
#[derive(Debug, PartialEq)]
pub(crate) enum CallParameters {
    Owned(Vec<Value>),
    Polymorphic(Vec<Value>, PolymorphicSite),
    Stack(usize),
}

impl From<Vec<Value>> for CallParameters {
    fn from(values: Vec<Value>) -> Self {
        Self::Owned(values)
    }
}

impl CallParameters {
    pub(crate) fn as_values<'a>(
        &'a self,
        caller: Option<&'a FrameState>,
    ) -> Result<Cow<'a, [Value]>> {
        match self {
            Self::Owned(values) | Self::Polymorphic(values, _) => Ok(Cow::Borrowed(values)),
            Self::Stack(count) => Ok(Cow::Owned(Self::caller(caller)?.stack.last_values(*count)?)),
        }
    }

    fn caller(caller: Option<&FrameState>) -> Result<&FrameState> {
        caller.ok_or_else(|| InternalError("Missing caller for stack arguments".to_owned()))
    }

    /// Transfer ownership directly into inline intrinsic argument storage.
    pub(crate) fn into_parameters(
        self,
        caller: Option<&mut FrameState>,
    ) -> Result<crate::Parameters> {
        match self {
            Self::Owned(values) => Ok(crate::Parameters::new(values)),
            Self::Polymorphic(values, site) => {
                let mut parameters = crate::Parameters::new(values);
                match site {
                    PolymorphicSite::MethodType(method_type) => {
                        parameters.set_call_site_type(method_type);
                    }
                    PolymorphicSite::Signature(signature) => {
                        parameters.set_call_site_signature(signature);
                    }
                }
                Ok(parameters)
            }
            Self::Stack(count) => {
                let caller = caller.ok_or_else(|| {
                    InternalError("Missing caller for stack arguments".to_owned())
                })?;
                Ok(caller.stack.drain_values(count)?.collect())
            }
        }
    }

    #[inline]
    pub(crate) fn initialize(
        self,
        state: &mut FrameState,
        class: &Class,
        method: &Method,
        caller: Option<&mut FrameState>,
    ) -> Result<Option<Vec<Value>>> {
        match self {
            Self::Owned(values) | Self::Polymorphic(values, _) => {
                if state.stack.is_unpinned_sync() {
                    state.reset_frame_values(
                        class,
                        method,
                        values.iter().map(FrameValue::from_value),
                    )?;
                    // Return owned values so caller drops their GlobalRoots outside stack.write().
                    Ok(Some(values))
                } else {
                    state.reset(class, method, values)?;
                    Ok(None)
                }
            }
            Self::Stack(count) => {
                let caller = caller.ok_or_else(|| {
                    InternalError("Missing caller for stack arguments".to_owned())
                })?;
                if state.stack.is_unpinned_sync() && caller.stack.is_unpinned_sync() {
                    state.reset_frame_values(
                        class,
                        method,
                        caller.stack.drain_frame_values(count)?,
                    )?;
                    Ok(None)
                } else if state.stack.is_unpinned_sync() {
                    let values: Vec<Value> = caller.stack.drain_values(count)?.collect();
                    state.reset_frame_values(
                        class,
                        method,
                        values.iter().map(FrameValue::from_value),
                    )?;
                    Ok(Some(values))
                } else {
                    state.reset(class, method, caller.stack.drain_values(count)?)?;
                    Ok(None)
                }
            }
        }
    }
}

impl Frame {
    /// Create a metadata-only frame for the specified class and method.
    ///
    /// JIT execution uses this frame for stack walking without allocating interpreter locals or an
    /// operand stack. The thread owns interpreter storage separately.
    pub fn new(thread: &Weak<Thread>, class: &Arc<Class>, method: &Arc<Method>) -> Self {
        let class_file_ptr = Self::resolve_class_file_ptr(class, method);
        let freeze_final_fields =
            method.name() == CONSTRUCTOR_NAME && class.has_final_instance_fields();
        Self {
            thread: thread.clone(),
            class: class.clone(),
            method: method.clone(),
            class_file_ptr,
            freeze_final_fields,
            instruction_index: AtomicUsize::new(0),
            invalid_program_counter: AtomicUsize::new(0),
            method_refs: OnceLock::new(),
            field_refs: OnceLock::new(),
            alloc_refs: OnceLock::new(),
            allocation_class: OnceLock::new(),
        }
    }

    #[inline]
    pub(crate) fn resolve_class_file_ptr(class: &Class, method: &Method) -> usize {
        method.class_file().map_or_else(
            || std::ptr::from_ref(class.class_file()) as usize,
            |cf| Arc::as_ptr(cf) as usize,
        )
    }

    #[inline]
    pub(crate) const fn class_file_ptr(&self) -> usize {
        self.class_file_ptr
    }

    /// Reuse metadata only while its Arc is unique, so stack-walker snapshots remain stable.
    pub(crate) fn reset(&mut self, class: &Arc<Class>, method: &Arc<Method>) {
        let new_cf_ptr = Self::resolve_class_file_ptr(class, method);
        if !Arc::ptr_eq(&self.class, class) || self.class_file_ptr != new_cf_ptr {
            self.method_refs.take();
            self.field_refs.take();
            self.alloc_refs.take();
            self.allocation_class.take();
            self.class = class.clone();
            self.class_file_ptr = new_cf_ptr;
        } else {
            if self
                .method_refs
                .get()
                .is_some_and(|refs| refs.is_invalidated())
            {
                self.method_refs.take();
            }
            if self
                .field_refs
                .get()
                .is_some_and(|refs| refs.is_invalidated())
            {
                self.field_refs.take();
            }
            if self
                .alloc_refs
                .get()
                .is_some_and(|refs| refs.is_invalidated())
            {
                self.alloc_refs.take();
                self.allocation_class.take();
            }
        }
        if !Arc::ptr_eq(&self.method, method) {
            self.method = method.clone();
        }
        self.freeze_final_fields =
            method.name() == CONSTRUCTOR_NAME && class.has_final_instance_fields();
        self.instruction_index.store(0, Ordering::Relaxed);
    }

    /// Returns `true` if normal exit from this frame must execute a JLS §17.5 `final`-field
    /// freeze fence (`Release` / `StoreStore`).
    #[inline]
    pub(crate) const fn freeze_final_fields(&self) -> bool {
        self.freeze_final_fields
    }

    /// Fast reset when reusing a cached frame already bound to the exact same `(class, method)`.
    #[inline]
    pub(crate) fn reset_same_method(&mut self) {
        if self
            .method_refs
            .get()
            .is_some_and(|refs| refs.is_invalidated())
        {
            self.method_refs.take();
        }
        if self
            .field_refs
            .get()
            .is_some_and(|refs| refs.is_invalidated())
        {
            self.field_refs.take();
        }
        if self
            .alloc_refs
            .get()
            .is_some_and(|refs| refs.is_invalidated())
        {
            self.alloc_refs.take();
            self.allocation_class.take();
        }
        self.instruction_index.store(0, Ordering::Relaxed);
    }

    /// Rebind this frame to a carrier thread after thawing a continuation.
    ///
    /// Updates `thread` in place when uniquely owned; otherwise creates a lightweight rebound
    /// copy preserving `class`, `method`, and program counter so existing snapshots remain intact.
    pub(crate) fn rebind_thread(frame: &mut Arc<Self>, new_thread: &Weak<Thread>) {
        if let Some(inner) = Arc::get_mut(frame) {
            inner.thread = new_thread.clone();
            return;
        }
        let rebound = Self::new(new_thread, &frame.class, &frame.method);
        rebound.instruction_index.store(
            frame.instruction_index.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        rebound.invalid_program_counter.store(
            frame.invalid_program_counter.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        *frame = Arc::new(rebound);
    }

    /// Get the thread that owns this frame.
    pub fn thread(&self) -> Result<Arc<Thread>> {
        match self.thread.upgrade() {
            Some(thread) => Ok(thread),
            None => Err(InternalError("Call stack is not available".to_string())),
        }
    }

    /// Get the class that owns this frame.
    pub fn class(&self) -> &Arc<Class> {
        &self.class
    }

    /// Get the method-pinned `ClassFile` when this frame has not been mutated via `class_mut`.
    #[inline]
    pub(crate) fn method_class_file(
        &self,
    ) -> Option<&Arc<ristretto_classfile::ClassFile<'static>>> {
        if self.class_file_ptr == 0 {
            None
        } else {
            self.method.class_file()
        }
    }

    /// Get the `Arc<ClassFile>` owning this frame's method (EMCP-safe across class redefinition
    /// and consistent with test mutations via `class_mut`).
    #[inline]
    pub(crate) fn class_file_arc(&self) -> Arc<ristretto_classfile::ClassFile<'static>> {
        self.method_class_file()
            .cloned()
            .unwrap_or_else(|| self.class.current_class_file())
    }

    /// Get the exact class file owning this frame's method (EMCP-safe across class redefinition).
    #[inline]
    pub fn class_file(&self) -> &ristretto_classfile::ClassFile<'static> {
        self.method_class_file()
            .map_or_else(|| self.class.class_file(), Arc::as_ref)
    }

    /// Get the exact constant pool owning this frame's method (EMCP-safe across class redefinition).
    #[inline]
    pub fn constant_pool(&self) -> &ristretto_classfile::ConstantPool<'static> {
        &self.class_file().constant_pool
    }

    /// Get a mutable reference to the class that owns this frame.
    pub fn class_mut(&mut self) -> &mut Arc<Class> {
        self.method_refs.take();
        self.field_refs.take();
        self.alloc_refs.take();
        self.allocation_class.take();
        self.class_file_ptr = 0;
        &mut self.class
    }

    #[inline]
    pub(crate) fn method_refs(&self) -> Result<&ClassReferences<MethodRefEntry>> {
        match self.method_refs.get() {
            Some(entries) => Ok(entries),
            None => self.initialize_method_refs(),
        }
    }

    #[cold]
    fn initialize_method_refs(&self) -> Result<&ClassReferences<MethodRefEntry>> {
        let entries = self
            .thread()?
            .vm()?
            .method_ref_cache()
            .for_class_file(&self.class, self.method_class_file());
        Ok(self.method_refs.get_or_init(|| entries))
    }

    #[inline]
    pub(crate) fn field_refs(&self) -> Result<&ClassReferences<FieldRefEntry>> {
        match self.field_refs.get() {
            Some(entries) => Ok(entries),
            None => self.initialize_field_refs(),
        }
    }

    #[cold]
    fn initialize_field_refs(&self) -> Result<&ClassReferences<FieldRefEntry>> {
        let entries = self
            .thread()?
            .vm()?
            .field_ref_cache()
            .for_class_file(&self.class, self.method_class_file());
        Ok(self.field_refs.get_or_init(|| entries))
    }

    #[inline]
    pub(crate) fn alloc_refs(&self) -> Result<&ClassReferences<AllocRefEntry>> {
        match self.alloc_refs.get() {
            Some(entries) => Ok(entries),
            None => self.initialize_alloc_refs(),
        }
    }

    #[cold]
    fn initialize_alloc_refs(&self) -> Result<&ClassReferences<AllocRefEntry>> {
        let entries = self
            .thread()?
            .vm()?
            .alloc_ref_cache()
            .for_class_file(&self.class, self.method_class_file());
        Ok(self.alloc_refs.get_or_init(|| entries))
    }

    /// The constant-pool index belongs to this frame's exact referring class.
    /// Cache only completed initialization. A recursive initializer may allocate
    /// its own class and then fail before other threads may use it.
    pub(crate) async fn allocation_class(&self, thread: &Thread, index: u16) -> Result<Arc<Class>> {
        if let Some((cached, class)) = self.allocation_class.get()
            && *cached == index
        {
            return Ok(class.clone());
        }
        let name = self.constant_pool().try_get_class(index)?;
        let class = crate::instruction::resolve_symbolic_class(thread, &self.class, name).await?;
        crate::instruction::check_new_target(&class)?;
        thread.initialize_class(&class).await?;
        if self.allocation_class.get().is_none() && matches!(class.is_initialized(), Ok(true)) {
            let _ = self.allocation_class.set((index, class.clone()));
        }
        Ok(class)
    }

    /// Get the method in this frame.
    pub fn method(&self) -> &Arc<Method> {
        &self.method
    }

    /// Returns the raw decoded instruction index cursor for internal interpreter replay.
    #[inline]
    pub(crate) fn instruction_index_raw(&self) -> usize {
        self.instruction_index.load(Ordering::Relaxed)
    }

    /// Returns the preserved invalid program counter byte offset for diagnostics.
    #[inline]
    pub(crate) fn invalid_program_counter_raw(&self) -> usize {
        self.invalid_program_counter.load(Ordering::Relaxed)
    }

    /// Sets the raw decoded instruction index cursor directly to a valid instruction boundary.
    #[inline]
    pub(crate) fn set_instruction_index(&self, index: usize) {
        self.instruction_index.store(index, Ordering::Relaxed);
    }

    /// Rewinds the decoded instruction index cursor by one instruction boundary if possible.
    #[inline]
    pub(crate) fn rewind_one_instruction(&self) {
        let idx = self.instruction_index.load(Ordering::Relaxed);
        if idx > 0 && idx != usize::MAX {
            self.instruction_index.store(idx - 1, Ordering::Relaxed);
        }
    }

    /// Get the current program counter in this frame.
    ///
    /// The program counter is the JVM byte offset in the code array of the method
    /// being executed. It's used to determine which instruction to execute next.
    #[inline]
    pub fn program_counter(&self) -> usize {
        self.method
            .instruction_offset(self.instruction_index.load(Ordering::Relaxed))
            .unwrap_or_else(|| self.invalid_program_counter.load(Ordering::Relaxed))
    }

    /// Set the current JVM byte offset in this frame. Invalid offsets are retained for
    /// diagnostics and rejected if interpreted execution resumes at them.
    #[inline]
    pub fn set_program_counter(&self, program_counter: usize) {
        let index = self
            .method
            .instruction_index(program_counter)
            .unwrap_or_else(|| {
                // Preserve an invalid requested PC for diagnostics without allowing execution
                // to mistake an operand byte for a decoded instruction index.
                self.invalid_program_counter
                    .store(program_counter, Ordering::Relaxed);
                usize::MAX
            });
        self.instruction_index.store(index, Ordering::Relaxed);
    }

    /// Execute the method in this frame
    ///
    /// # Overview
    ///
    /// This method runs the bytecode instructions of the current method in the frame.
    /// It sets up the local variables with the provided parameters, creates an operand
    /// stack, and executes each instruction in sequence until the method returns or
    /// an exception is thrown and not handled within the method.
    ///
    /// # Error Handling
    ///
    /// This method handles two types of errors:
    /// 1. Java exceptions: When a Java exception is thrown, the method attempts to find
    ///    an appropriate exception handler within the current method. If found, execution
    ///    continues at the handler. If not, the exception is propagated to the caller.
    /// 2. VM errors: Invalid program counter, stack overflow, etc. These are converted to
    ///    Java exceptions where possible.
    ///
    /// # Bytecode Execution Process
    ///
    /// 1. Initialize local variables with the provided parameters
    /// 2. Create an operand stack with the max stack size defined in the method
    /// 3. For each instruction:
    ///    - Load the instruction at the current program counter
    ///    - Execute the instruction, which may modify locals and stack
    ///    - Process the execution result (continue, jump, or return)
    pub async fn execute(&self, parameters: Vec<Value>) -> Result<Option<Value>> {
        let thread = self.thread()?;
        thread.execute(&self.class, &self.method, &parameters).await
    }

    /// Execute a bounded batch of bytecodes, returning early for method calls or returns.
    ///
    /// The interpreter owns mutable state across the batch, including across async handlers.
    /// The program counter remains current for exceptions and stack walking, and the thread's
    /// instruction budget preserves cooperative scheduling across batches and method calls.
    pub(crate) async fn execute_batch(
        &self,
        thread: &Thread,
        state: &mut FrameState,
    ) -> Result<ExecutionResult> {
        let debug = event_enabled!(Level::DEBUG);
        let mut remaining = INSTRUCTION_BATCH_SIZE;
        while remaining != 0 {
            let boundary = self.execute_sync_batch(thread, state, &mut remaining, debug)?;
            match self.resume_batch(state, boundary).await? {
                ExecutionResult::Continue => {}
                result => return Ok(result),
            }
        }
        Ok(ExecutionResult::Continue)
    }

    /// Resume a synchronous boundary with the stack unlocked, allowing Java reentry and
    /// cancellation to use the ordinary frame-state lease.
    pub(crate) async fn resume_batch(
        &self,
        state: &mut FrameState,
        boundary: BatchExit,
    ) -> Result<ExecutionResult> {
        let boundary = if matches!(boundary, BatchExit::Yield) {
            // This opcode already consumed budget before yielding. Resume through the same
            // loop for exactly one instruction without charging or logging it again.
            // Cooperative hosts drive queued collection work at the unlocked
            // instruction boundary before handing the task back to the executor.
            #[cfg(target_family = "wasm")]
            if let Ok(thread) = self.thread() {
                crate::fast_jit::wasm_rt::note_thread_active(thread.id());
                if let Ok(vm) = thread.vm() {
                    crate::fast_jit::wasm_rt::step_gc_coop_slice(vm.garbage_collector());
                }
            }
            #[cfg(target_family = "wasm")]
            if crate::fast_jit::wasm_rt::should_yield_on_interpreter_batch() {
                tokio::task::yield_now().await;
            }
            #[cfg(not(target_family = "wasm"))]
            tokio::task::yield_now().await;
            let thread = self.thread()?;
            #[cfg(target_family = "wasm")]
            crate::fast_jit::wasm_rt::note_thread_active(thread.id());
            self.execute_sync_instructions::<false, false>(
                &mut thread.instruction_budget(),
                state,
                &mut 1,
            )?
        } else {
            boundary
        };
        let result = match boundary {
            BatchExit::Complete(ExecutionResult::ContinueAtInstruction(next)) => {
                self.instruction_index.store(next, Ordering::Relaxed);
                return Ok(ExecutionResult::Continue);
            }
            BatchExit::Complete(result) => return Ok(result),
            BatchExit::ReturnFrame(fv) => {
                let value = fv.into_value(state.stack.collector(), None);
                return Ok(ExecutionResult::Return(Some(value)));
            }
            BatchExit::Async(instruction) => {
                // Loading/bootstrap work can re-enter Java execution. Keep the recursive
                // future boundary here, reached only after a synchronous cache miss.
                Box::pin(self.process_async(&mut state.stack, &instruction)).await
            }
            BatchExit::Fault(error) => Err(error),
            BatchExit::Yield => {
                return Err(InternalError("Unbudgeted dispatch yielded".to_owned()));
            }
        };

        match result {
            Ok(ExecutionResult::Continue) => {
                self.instruction_index.store(
                    self.instruction_index.load(Ordering::Relaxed) + 1,
                    Ordering::Relaxed,
                );
                Ok(ExecutionResult::Continue)
            }
            Ok(ExecutionResult::ContinueAtInstruction(next)) => {
                self.instruction_index.store(next, Ordering::Relaxed);
                Ok(ExecutionResult::Continue)
            }
            Ok(result) => Ok(result),
            Err(error) => {
                Self::handle_error_with_stack(self, &mut state.stack, error, true).await?;
                Ok(ExecutionResult::Continue)
            }
        }
    }

    pub(crate) fn execute_sync_batch(
        &self,
        thread: &Thread,
        state: &mut FrameState,
        remaining: &mut usize,
        debug: bool,
    ) -> Result<BatchExit> {
        self.execute_sync_batch_with_budget(
            &mut thread.instruction_budget(),
            state,
            remaining,
            debug,
        )
    }

    /// Keep ordinary bytecodes out of the async state machine. All opcodes use this dispatch
    /// loop; no instruction sequences or workload-specific patterns are recognized.
    #[inline]
    pub(crate) fn execute_sync_batch_with_budget(
        &self,
        budget: &mut crate::thread::InstructionBudget<'_>,
        state: &mut FrameState,
        remaining: &mut usize,
        debug: bool,
    ) -> Result<BatchExit> {
        // Select logging once per batch so the ordinary loop has no per-opcode debug branch.
        if debug {
            self.execute_sync_instructions::<true, true>(budget, state, remaining)
        } else {
            self.execute_sync_instructions::<true, false>(budget, state, remaining)
        }
    }

    /// Resume this frame after a method call completes successfully.
    pub(crate) fn complete_call(
        &self,
        state: &mut FrameState,
        value: Option<Value>,
        has_return_type: bool,
    ) -> Result<()> {
        if has_return_type {
            // An intrinsic returning `None` for a non-void method denotes a null reference (for example, `TimeZone.getSystemGMTOffsetID`, whose native contract already documents null as its "no fixed offset" result); pushing it keeps the caller's operand stack balanced.
            let value = value.unwrap_or_else(Value::null);
            state.stack.push(value)?;
        }
        self.instruction_index.store(
            self.instruction_index.load(Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
        Ok(())
    }

    /// Zero-refcount completion of a synchronous interpreted call returning a raw `FrameValue`.
    #[inline]
    pub(crate) fn complete_call_frame(
        &self,
        state: &mut FrameState,
        value: FrameValue,
        has_return_type: bool,
    ) -> Result<()> {
        if has_return_type {
            state.stack.push_frame_value(value)?;
        }
        self.instruction_index.store(
            self.instruction_index.load(Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
        Ok(())
    }

    /// Deliver an error raised by a callee to this frame.
    pub(crate) async fn handle_error(
        &self,
        state: &mut FrameState,
        error: crate::Error,
    ) -> Result<()> {
        Self::handle_error_with_stack(self, &mut state.stack, error, false).await
    }

    async fn handle_error_with_stack(
        frame: &Self,
        stack: &mut OperandStack,
        error: crate::Error,
        is_initial_throw: bool,
    ) -> Result<()> {
        if matches!(
            error,
            crate::Error::Exit(_)
                | crate::Error::ContinuationYield
                | crate::Error::ContinuationPreempt { .. }
        ) {
            return Err(error);
        }
        let throwable = if let crate::Error::Throwable(throwable) = error {
            throwable
        } else {
            let thread = frame.thread()?;
            // Implicit exceptions need constructor headroom even when the Java stack is full.
            let _overflow_reserve = thread.stack_overflow_reserve();
            convert_error_to_throwable(&thread, error).await?
        };
        if is_initial_throw
            && let Ok(thread) = frame.thread()
            && !thread.is_debug_exempt()
            && let Ok(vm) = thread.vm()
            && vm.jvmti_manager().has_exception_events()
        {
            let catch_location = thread.find_catch_location(frame, &throwable);
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::Exception {
                    thread_id: thread.id(),
                    location: crate::jvmti::JvmtiLocation {
                        class: frame.class().clone(),
                        method: frame.method().clone(),
                        bci: frame.program_counter(),
                    },
                    exception: throwable.clone(),
                    catch_location,
                });
        }
        let handler_program_counter = process_throwable(frame, stack, throwable.clone()).await?;
        frame.set_program_counter(handler_program_counter);
        if let Ok(thread) = frame.thread()
            && !thread.is_debug_exempt()
            && let Ok(vm) = thread.vm()
            && vm.jvmti_manager().has_exception_events()
        {
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ExceptionCatch {
                    thread_id: thread.id(),
                    location: crate::jvmti::JvmtiLocation {
                        class: frame.class().clone(),
                        method: frame.method().clone(),
                        bci: handler_program_counter,
                    },
                    exception: throwable,
                });
        }
        Ok(())
    }

    /// Number of Java stack slots reserved by this frame.
    pub(crate) fn stack_slots(&self) -> Result<usize> {
        Self::stack_slots_for(&self.method)
    }

    /// Number of Java stack slots required by a method before its frame is allocated.
    pub(crate) fn stack_slots_for(method: &Method) -> Result<usize> {
        method
            .max_locals()
            .checked_add(method.max_stack())
            .and_then(|slots| slots.checked_add(1))
            .ok_or_else(|| StackOverflowError("Java stack slot count overflow".to_string()).into())
    }

    /// Debug the execution of an instruction in this frame
    ///
    /// # Overview
    ///
    /// This method logs detailed debug information about the current execution state
    /// of the frame, including local variables, operand stack, program counter, and
    /// the instruction about to be executed. It's only called when debug-level logging
    /// is enabled.
    ///
    /// # Debug Output
    ///
    /// The method logs the following information:
    /// - Class name, method name, method descriptor, and source file with line number (if available)
    /// - Contents of the local variables array
    /// - Current operand stack contents and remaining stack size
    /// - Current program counter and formatted instruction string
    ///
    /// # Implementation Note
    ///
    /// This is only invoked when the debug log level is enabled, minimizing performance impact.
    #[cold]
    #[inline(never)]
    fn debug_execute(
        &self,
        locals: &LocalVariables,
        stack: &OperandStack,
        instruction: &Instruction,
    ) -> Result<()> {
        let program_counter = self.program_counter();
        let class_name = self.class.name();
        let method_name = self.method.name();
        let method_descriptor = self.method.descriptor();
        let source = if let Some(source_file) = self.class.source_file() {
            let line_number = self.method.line_number(program_counter);
            format!(" ({source_file}:{line_number})")
        } else {
            String::new()
        };
        let constant_pool = self.constant_pool();
        let instruction = instruction.to_formatted_string(constant_pool)?;
        debug!("  frame: {class_name}.{method_name}{method_descriptor}{source}");
        debug!("    locals: {locals}");
        debug!("    stack: {stack}");
        debug!("    pc: {program_counter}; instruction: {instruction}");
        Ok(())
    }

    /// Construct concrete futures only for loading, initialization, or other async work.
    pub(crate) async fn process_async(
        &self,
        stack: &mut OperandStack,
        instruction: &Instruction,
    ) -> Result<ExecutionResult> {
        match instruction {
            Instruction::Getstatic(index) => getstatic(self, stack, *index).await,
            Instruction::Putstatic(index) => putstatic(self, stack, *index).await,
            Instruction::Getfield(index) => getfield(self, stack, *index).await,
            Instruction::Putfield(index) => putfield(self, stack, *index).await,
            Instruction::Invokevirtual(index) => invokevirtual(self, stack, *index).await,
            Instruction::Invokespecial(index) => invokespecial(self, stack, *index).await,
            Instruction::Invokestatic(index) => invokestatic(self, stack, *index).await,
            Instruction::Invokeinterface(index, count) => {
                invokeinterface(self, stack, *index, *count).await
            }
            Instruction::Invokedynamic(index) => Box::pin(invokedynamic(self, stack, *index)).await,
            Instruction::Aastore => Box::pin(aastore(self, stack)).await,
            Instruction::New(index) => new(self, stack, *index).await,
            Instruction::Newarray(array_type) => {
                newarray(self, stack, array_type).await?;
                #[cfg(target_family = "wasm")]
                if !ristretto_gc::cell::has_guards()
                    && let Ok(thread) = self.thread()
                    && let Ok(vm) = thread.vm()
                {
                    crate::fast_jit::wasm_rt::step_gc_coop_slice(vm.garbage_collector());
                }
                Ok(ExecutionResult::Continue)
            }
            Instruction::Anewarray(index) => anewarray(self, stack, *index).await,
            Instruction::Athrow => athrow(stack).map(|()| ExecutionResult::Continue),
            Instruction::Checkcast(index) => checkcast(self, stack, *index).await,
            Instruction::Instanceof(index) => instanceof(self, stack, *index).await,
            Instruction::Monitorenter => monitorenter(self, stack).await,
            Instruction::Monitorexit => monitorexit(self, stack).await,
            Instruction::Multianewarray(index, dimensions) => {
                multianewarray(self, stack, *index, *dimensions).await
            }
            Instruction::Ldc(index) => {
                crate::instruction::load_constant_async(self, stack, u16::from(*index)).await
            }
            Instruction::Ldc_w(index) => {
                crate::instruction::load_constant_async(self, stack, *index).await
            }
            Instruction::Ldc2_w(index) => match crate::instruction::ldc2_w(self, stack, *index)? {
                InstructionResult::Sync(result) => Ok(result),
                InstructionResult::Async(_) => {
                    crate::instruction::load_constant_async(self, stack, *index).await
                }
            },
            _ => Err(InternalError(format!(
                "Unexpected slow instruction: {instruction:?}"
            ))),
        }
    }
}

impl ristretto_types::Frame for Frame {
    fn class(&self) -> &Arc<Class> {
        &self.class
    }

    fn method(&self) -> &Arc<Method> {
        &self.method
    }

    fn program_counter(&self) -> usize {
        Self::program_counter(self)
    }
}
