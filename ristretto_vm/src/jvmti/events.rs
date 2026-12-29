//! JVMTI phases, event types, breakpoint/watchpoint keys, step states, and callbacks.

use ristretto_classloader::{Class, Method, Value};
use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

/// Current execution phase of the VM as defined by JVMTI (`jvmtiPhase`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JvmtiPhase {
    /// Native agent `Agent_OnLoad` phase (`JVMTI_PHASE_ONLOAD = 1`).
    OnLoad = 1,
    /// Early VM bootstrap before `VMStart` (`JVMTI_PHASE_PRIMORDIAL = 2`).
    Primordial = 2,
    /// Fully initialized VM (`JVMTI_PHASE_LIVE = 4`).
    Live = 4,
    /// Between `VMStart` and `VMInit` (`JVMTI_PHASE_START = 6`).
    Start = 6,
    /// After `VMDeath` (`JVMTI_PHASE_DEAD = 8`).
    Dead = 8,
}

impl JvmtiPhase {
    /// Converts a raw numeric phase code back into [`JvmtiPhase`].
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::OnLoad,
            2 => Self::Primordial,
            6 => Self::Start,
            8 => Self::Dead,
            _ => Self::Live,
        }
    }
}

/// JVMTI event identifiers (`jvmtiEvent`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JvmtiEvent {
    /// VM initialization completed (`JVMTI_EVENT_VM_INIT = 50`).
    VmInit = 50,
    /// VM termination (`JVMTI_EVENT_VM_DEATH = 51`).
    VmDeath = 51,
    /// Platform thread started (`JVMTI_EVENT_THREAD_START = 52`).
    ThreadStart = 52,
    /// Platform thread ended (`JVMTI_EVENT_THREAD_END = 53`).
    ThreadEnd = 53,
    /// Class file load hook (`JVMTI_EVENT_CLASS_FILE_LOAD_HOOK = 54`).
    ClassFileLoadHook = 54,
    /// Class loaded (`JVMTI_EVENT_CLASS_LOAD = 55`).
    ClassLoad = 55,
    /// Class prepared/linked (`JVMTI_EVENT_CLASS_PREPARE = 56`).
    ClassPrepare = 56,
    /// VM start (`JVMTI_EVENT_VM_START = 57`).
    VmStart = 57,
    /// Exception thrown (`JVMTI_EVENT_EXCEPTION = 58`).
    Exception = 58,
    /// Exception caught (`JVMTI_EVENT_EXCEPTION_CATCH = 59`).
    ExceptionCatch = 59,
    /// Single step reached (`JVMTI_EVENT_SINGLE_STEP = 60`).
    SingleStep = 60,
    /// Watched frame popped (`JVMTI_EVENT_FRAME_POP = 61`).
    FramePop = 61,
    /// Breakpoint hit (`JVMTI_EVENT_BREAKPOINT = 62`).
    Breakpoint = 62,
    /// Watched field read (`JVMTI_EVENT_FIELD_ACCESS = 63`).
    FieldAccess = 63,
    /// Watched field modified (`JVMTI_EVENT_FIELD_MODIFICATION = 64`).
    FieldModification = 64,
    /// Method entered (`JVMTI_EVENT_METHOD_ENTRY = 65`).
    MethodEntry = 65,
    /// Method exited (`JVMTI_EVENT_METHOD_EXIT = 66`).
    MethodExit = 66,
    /// Native method bound (`JVMTI_EVENT_NATIVE_METHOD_BIND = 67`).
    NativeMethodBind = 67,
    /// Compiled method loaded (`JVMTI_EVENT_COMPILED_METHOD_LOAD = 68`).
    CompiledMethodLoad = 68,
    /// Compiled method unloaded (`JVMTI_EVENT_COMPILED_METHOD_UNLOAD = 69`).
    CompiledMethodUnload = 69,
    /// Dynamic code generated (`JVMTI_EVENT_DYNAMIC_CODE_GENERATED = 70`).
    DynamicCodeGenerated = 70,
    /// Data dump requested (`JVMTI_EVENT_DATA_DUMP_REQUEST = 71`).
    DataDumpRequest = 71,
    /// Monitor wait started (`JVMTI_EVENT_MONITOR_WAIT = 73`).
    MonitorWait = 73,
    /// Monitor wait finished (`JVMTI_EVENT_MONITOR_WAITED = 74`).
    MonitorWaited = 74,
    /// Monitor contended enter (`JVMTI_EVENT_MONITOR_CONTENDED_ENTER = 75`).
    MonitorContendedEnter = 75,
    /// Monitor contended entered (`JVMTI_EVENT_MONITOR_CONTENDED_ENTERED = 76`).
    MonitorContendedEntered = 76,
    /// Resource exhausted (`JVMTI_EVENT_RESOURCE_EXHAUSTED = 80`).
    ResourceExhausted = 80,
    /// Garbage collection started (`JVMTI_EVENT_GARBAGE_COLLECTION_START = 81`).
    GarbageCollectionStart = 81,
    /// Garbage collection finished (`JVMTI_EVENT_GARBAGE_COLLECTION_FINISH = 82`).
    GarbageCollectionFinish = 82,
    /// Tagged object freed (`JVMTI_EVENT_OBJECT_FREE = 83`).
    ObjectFree = 83,
    /// VM object allocated (`JVMTI_EVENT_VM_OBJECT_ALLOC = 84`).
    VmObjectAlloc = 84,
    /// Sampled object allocation (`JVMTI_EVENT_SAMPLED_OBJECT_ALLOC = 86`).
    SampledObjectAlloc = 86,
    /// Virtual thread started (`JVMTI_EVENT_VIRTUAL_THREAD_START = 87`).
    VirtualThreadStart = 87,
    /// Virtual thread ended (`JVMTI_EVENT_VIRTUAL_THREAD_END = 88`).
    VirtualThreadEnd = 88,
    /// Virtual thread mounted on carrier thread.
    VirtualThreadMount = 89,
    /// Virtual thread unmounted from carrier thread.
    VirtualThreadUnmount = 90,
}

impl JvmtiEvent {
    /// Converts a raw numeric `jvmtiEvent` value into [`JvmtiEvent`], if recognized.
    #[must_use]
    pub const fn from_code(code: i32) -> Option<Self> {
        match code {
            50 => Some(Self::VmInit),
            51 => Some(Self::VmDeath),
            52 => Some(Self::ThreadStart),
            53 => Some(Self::ThreadEnd),
            54 => Some(Self::ClassFileLoadHook),
            55 => Some(Self::ClassLoad),
            56 => Some(Self::ClassPrepare),
            57 => Some(Self::VmStart),
            58 => Some(Self::Exception),
            59 => Some(Self::ExceptionCatch),
            60 => Some(Self::SingleStep),
            61 => Some(Self::FramePop),
            62 => Some(Self::Breakpoint),
            63 => Some(Self::FieldAccess),
            64 => Some(Self::FieldModification),
            65 => Some(Self::MethodEntry),
            66 => Some(Self::MethodExit),
            67 => Some(Self::NativeMethodBind),
            68 => Some(Self::CompiledMethodLoad),
            69 => Some(Self::CompiledMethodUnload),
            70 => Some(Self::DynamicCodeGenerated),
            71 => Some(Self::DataDumpRequest),
            73 => Some(Self::MonitorWait),
            74 => Some(Self::MonitorWaited),
            75 => Some(Self::MonitorContendedEnter),
            76 => Some(Self::MonitorContendedEntered),
            80 => Some(Self::ResourceExhausted),
            81 => Some(Self::GarbageCollectionStart),
            82 => Some(Self::GarbageCollectionFinish),
            83 => Some(Self::ObjectFree),
            84 => Some(Self::VmObjectAlloc),
            86 => Some(Self::SampledObjectAlloc),
            87 => Some(Self::VirtualThreadStart),
            88 => Some(Self::VirtualThreadEnd),
            89 => Some(Self::VirtualThreadMount),
            90 => Some(Self::VirtualThreadUnmount),
            _ => None,
        }
    }

    /// Returns a compact bit position (`0..64`) for fast event mask checks.
    #[must_use]
    #[expect(
        clippy::cast_sign_loss,
        reason = "all JvmtiEvent discriminants are >= 50"
    )]
    pub const fn bit(self) -> u64 {
        let offset = (self as i32 - 50) as u32;
        1u64 << offset
    }
}

/// Stepping granularity (matching JDWP `StepSize`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StepSize {
    /// Step by a single bytecode instruction (`MIN = 0`).
    Min = 0,
    /// Step to the next source line (`LINE = 1`).
    Line = 1,
}

/// Stepping call-depth filter (matching JDWP `StepDepth`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StepDepth {
    /// Step into called methods (`INTO = 0`).
    Into = 0,
    /// Step over called methods (`OVER = 1`).
    Over = 1,
    /// Step out of the current method (`OUT = 2`).
    Out = 2,
}

/// Per-thread single-stepping state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StepState {
    /// Stepping granularity (instruction vs. line).
    pub size: StepSize,
    /// Stepping depth policy (into, over, or out).
    pub depth: StepDepth,
    /// Call stack depth when stepping started.
    pub start_depth: usize,
    /// Source line number when stepping started (`0` if unavailable).
    pub start_line: usize,
    /// Pointer identity of the [`Method`] when stepping started.
    pub start_method_ptr: usize,
    /// Bytecode index when stepping started.
    pub start_bci: usize,
    /// Whether this step request has observed at least one instruction transition since arming.
    pub moved: bool,
}

impl StepState {
    /// Returns `true` if stopping at `(stack_depth, method_ptr, bci, line)` satisfies this step
    /// state.
    #[must_use]
    pub fn should_fire(
        &mut self,
        stack_depth: usize,
        method_ptr: usize,
        bci: usize,
        line: usize,
    ) -> bool {
        // Ignore the initial instruction if we haven't executed past the arming point yet.
        if !self.moved {
            self.moved = true;
            if stack_depth == self.start_depth
                && method_ptr == self.start_method_ptr
                && bci == self.start_bci
            {
                return false;
            }
        }

        match self.depth {
            StepDepth::Out => stack_depth < self.start_depth,
            StepDepth::Over => {
                if stack_depth > self.start_depth {
                    return false;
                }
                if stack_depth < self.start_depth {
                    return true;
                }
                match self.size {
                    StepSize::Min => true,
                    StepSize::Line => {
                        method_ptr != self.start_method_ptr
                            || (line != 0 && line != self.start_line)
                    }
                }
            }
            StepDepth::Into => match self.size {
                StepSize::Min => true,
                StepSize::Line => {
                    stack_depth != self.start_depth
                        || method_ptr != self.start_method_ptr
                        || (line != 0 && line != self.start_line)
                }
            },
        }
    }
}

/// Canonical lookup key for a bytecode breakpoint.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BreakpointKey {
    /// Internal JVM class name (e.g. `"com/example/App"`).
    pub class_name: String,
    /// Method name (e.g. `"main"`).
    pub method_name: String,
    /// Method descriptor (e.g. `"([Ljava/lang/String;)V"`).
    pub method_descriptor: String,
    /// Bytecode index within the method.
    pub bci: usize,
}

impl BreakpointKey {
    /// Creates a new breakpoint key from a class, method, and bytecode offset.
    #[must_use]
    pub fn new(class: &Class, method: &Method, bci: usize) -> Self {
        Self {
            class_name: class.name().to_owned(),
            method_name: method.name().to_owned(),
            method_descriptor: method.descriptor().to_owned(),
            bci,
        }
    }
}

/// Canonical lookup key for a field access or modification watchpoint.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FieldWatchKey {
    /// Internal JVM declaring class name (e.g. `"com/example/App"`).
    pub class_name: String,
    /// Declared field name.
    pub field_name: String,
}

impl FieldWatchKey {
    /// Creates a new field watch key.
    #[must_use]
    pub fn new(class_name: impl Into<String>, field_name: impl Into<String>) -> Self {
        Self {
            class_name: class_name.into(),
            field_name: field_name.into(),
        }
    }
}

/// Concrete JVM bytecode location reported in JVMTI events and stack traces.
#[derive(Clone, Debug)]
pub struct JvmtiLocation {
    /// Declaring class of the method.
    pub class: Arc<Class>,
    /// Method being executed.
    pub method: Arc<Method>,
    /// Bytecode index (byte offset in the method's `Code` attribute).
    pub bci: usize,
}

/// Payload carried by a JVMTI event notification.
#[derive(Clone, Debug)]
pub enum JvmtiEventData {
    /// VM start notification.
    VmStart {
        /// Primordial thread ID.
        thread_id: u64,
    },
    /// VM initialization complete notification.
    VmInit {
        /// Primordial thread ID.
        thread_id: u64,
    },
    /// VM termination notification.
    VmDeath,
    /// Platform thread start notification.
    ThreadStart {
        /// Internal thread ID.
        thread_id: u64,
        /// Java `java.lang.Thread` object.
        thread_object: Value,
    },
    /// Platform thread end notification.
    ThreadEnd {
        /// Internal thread ID.
        thread_id: u64,
        /// Java `java.lang.Thread` object.
        thread_object: Value,
    },
    /// Class loaded notification.
    ClassLoad {
        /// Loading thread ID.
        thread_id: u64,
        /// Loaded class.
        class: Arc<Class>,
    },
    /// Class prepared/linked notification.
    ClassPrepare {
        /// Preparing thread ID.
        thread_id: u64,
        /// Prepared class.
        class: Arc<Class>,
    },
    /// Breakpoint hit notification.
    Breakpoint {
        /// Event thread ID.
        thread_id: u64,
        /// Breakpoint bytecode location.
        location: JvmtiLocation,
    },
    /// Single-step notification.
    SingleStep {
        /// Event thread ID.
        thread_id: u64,
        /// Current bytecode location.
        location: JvmtiLocation,
    },
    /// Method entry notification.
    MethodEntry {
        /// Event thread ID.
        thread_id: u64,
        /// Declaring class.
        class: Arc<Class>,
        /// Entered method.
        method: Arc<Method>,
    },
    /// Method exit notification.
    MethodExit {
        /// Event thread ID.
        thread_id: u64,
        /// Declaring class.
        class: Arc<Class>,
        /// Exiting method.
        method: Arc<Method>,
        /// Whether the method exited via an uncaught exception.
        was_popped_by_exception: bool,
        /// Normal return value (`None` for void methods or exception exits).
        return_value: Option<Value>,
    },
    /// Frame pop notification registered via `NotifyFramePop`.
    FramePop {
        /// Event thread ID.
        thread_id: u64,
        /// Declaring class.
        class: Arc<Class>,
        /// Popped method.
        method: Arc<Method>,
        /// Whether the frame was popped due to an exception.
        was_popped_by_exception: bool,
    },
    /// Field access watchpoint notification.
    FieldAccess {
        /// Event thread ID.
        thread_id: u64,
        /// Bytecode location of the read instruction.
        location: JvmtiLocation,
        /// Declaring class of the accessed field.
        field_class: Arc<Class>,
        /// Accessed field name.
        field_name: String,
        /// Receiver object (`None` for static fields).
        object: Option<Value>,
    },
    /// Field modification watchpoint notification.
    FieldModification {
        /// Event thread ID.
        thread_id: u64,
        /// Bytecode location of the write instruction.
        location: JvmtiLocation,
        /// Declaring class of the modified field.
        field_class: Arc<Class>,
        /// Modified field name.
        field_name: String,
        /// Receiver object (`None` for static fields).
        object: Option<Value>,
        /// New value about to be written.
        new_value: Value,
    },
    /// Exception thrown notification.
    Exception {
        /// Event thread ID.
        thread_id: u64,
        /// Throw bytecode location.
        location: JvmtiLocation,
        /// Thrown `java.lang.Throwable` object.
        exception: Value,
        /// Handler location if caught, or `None` if uncaught.
        catch_location: Option<JvmtiLocation>,
    },
    /// Exception catch notification.
    ExceptionCatch {
        /// Event thread ID.
        thread_id: u64,
        /// Catch handler bytecode location.
        location: JvmtiLocation,
        /// Caught `java.lang.Throwable` object.
        exception: Value,
    },
    /// Virtual thread start notification.
    VirtualThreadStart {
        /// Carrier thread ID.
        carrier_thread_id: u64,
        /// `java.lang.VirtualThread` object.
        virtual_thread: Value,
    },
    /// Virtual thread end notification.
    VirtualThreadEnd {
        /// Carrier thread ID.
        carrier_thread_id: u64,
        /// `java.lang.VirtualThread` object.
        virtual_thread: Value,
    },
    /// Virtual thread mount notification.
    VirtualThreadMount {
        /// Carrier thread ID.
        carrier_thread_id: u64,
        /// `java.lang.VirtualThread` object.
        virtual_thread: Value,
        /// Whether intermediate frames are hidden.
        hide: bool,
    },
    /// Virtual thread unmount notification.
    VirtualThreadUnmount {
        /// Carrier thread ID.
        carrier_thread_id: u64,
        /// `java.lang.VirtualThread` object.
        virtual_thread: Value,
        /// Whether intermediate frames are hidden.
        hide: bool,
    },
}

impl JvmtiEventData {
    /// Returns the corresponding [`JvmtiEvent`] variant for this payload.
    #[must_use]
    pub const fn event_kind(&self) -> JvmtiEvent {
        match self {
            Self::VmStart { .. } => JvmtiEvent::VmStart,
            Self::VmInit { .. } => JvmtiEvent::VmInit,
            Self::VmDeath => JvmtiEvent::VmDeath,
            Self::ThreadStart { .. } => JvmtiEvent::ThreadStart,
            Self::ThreadEnd { .. } => JvmtiEvent::ThreadEnd,
            Self::ClassLoad { .. } => JvmtiEvent::ClassLoad,
            Self::ClassPrepare { .. } => JvmtiEvent::ClassPrepare,
            Self::Breakpoint { .. } => JvmtiEvent::Breakpoint,
            Self::SingleStep { .. } => JvmtiEvent::SingleStep,
            Self::MethodEntry { .. } => JvmtiEvent::MethodEntry,
            Self::MethodExit { .. } => JvmtiEvent::MethodExit,
            Self::FramePop { .. } => JvmtiEvent::FramePop,
            Self::FieldAccess { .. } => JvmtiEvent::FieldAccess,
            Self::FieldModification { .. } => JvmtiEvent::FieldModification,
            Self::Exception { .. } => JvmtiEvent::Exception,
            Self::ExceptionCatch { .. } => JvmtiEvent::ExceptionCatch,
            Self::VirtualThreadStart { .. } => JvmtiEvent::VirtualThreadStart,
            Self::VirtualThreadEnd { .. } => JvmtiEvent::VirtualThreadEnd,
            Self::VirtualThreadMount { .. } => JvmtiEvent::VirtualThreadMount,
            Self::VirtualThreadUnmount { .. } => JvmtiEvent::VirtualThreadUnmount,
        }
    }

    /// Returns the event's thread ID, if thread-scoped.
    #[must_use]
    pub const fn thread_id(&self) -> Option<u64> {
        match self {
            Self::VmStart { thread_id }
            | Self::VmInit { thread_id }
            | Self::ThreadStart { thread_id, .. }
            | Self::ThreadEnd { thread_id, .. }
            | Self::ClassLoad { thread_id, .. }
            | Self::ClassPrepare { thread_id, .. }
            | Self::Breakpoint { thread_id, .. }
            | Self::SingleStep { thread_id, .. }
            | Self::MethodEntry { thread_id, .. }
            | Self::MethodExit { thread_id, .. }
            | Self::FramePop { thread_id, .. }
            | Self::FieldAccess { thread_id, .. }
            | Self::FieldModification { thread_id, .. }
            | Self::Exception { thread_id, .. }
            | Self::ExceptionCatch { thread_id, .. } => Some(*thread_id),
            Self::VirtualThreadStart {
                carrier_thread_id, ..
            }
            | Self::VirtualThreadEnd {
                carrier_thread_id, ..
            }
            | Self::VirtualThreadMount {
                carrier_thread_id, ..
            }
            | Self::VirtualThreadUnmount {
                carrier_thread_id, ..
            } => Some(*carrier_thread_id),
            Self::VmDeath => None,
        }
    }
}

/// Callback closure type invoked synchronously when a JVMTI event fires.
pub type JvmtiCallback = Arc<dyn Fn(&JvmtiEventData) + Send + Sync>;

/// Set of event callbacks registered on a [`super::JvmtiEnv`].
#[derive(Clone, Default)]
pub struct JvmtiEventCallbacks {
    /// Catch-all callback invoked for every enabled event delivered to this environment.
    pub on_event: Option<JvmtiCallback>,
    /// Callback invoked for `Breakpoint` events.
    pub on_breakpoint: Option<JvmtiCallback>,
    /// Callback invoked for `SingleStep` events.
    pub on_single_step: Option<JvmtiCallback>,
    /// Callback invoked for `MethodEntry` events.
    pub on_method_entry: Option<JvmtiCallback>,
    /// Callback invoked for `MethodExit` events.
    pub on_method_exit: Option<JvmtiCallback>,
    /// Callback invoked for `FramePop` events.
    pub on_frame_pop: Option<JvmtiCallback>,
    /// Callback invoked for `FieldAccess` events.
    pub on_field_access: Option<JvmtiCallback>,
    /// Callback invoked for `FieldModification` events.
    pub on_field_modification: Option<JvmtiCallback>,
    /// Callback invoked for `Exception` events.
    pub on_exception: Option<JvmtiCallback>,
    /// Callback invoked for `ExceptionCatch` events.
    pub on_exception_catch: Option<JvmtiCallback>,
    /// Callback invoked for `ClassLoad` events.
    pub on_class_load: Option<JvmtiCallback>,
    /// Callback invoked for `ClassPrepare` events.
    pub on_class_prepare: Option<JvmtiCallback>,
    /// Callback invoked for `ThreadStart` events.
    pub on_thread_start: Option<JvmtiCallback>,
    /// Callback invoked for `ThreadEnd` events.
    pub on_thread_end: Option<JvmtiCallback>,
    /// Callback invoked for `VmStart` events.
    pub on_vm_start: Option<JvmtiCallback>,
    /// Callback invoked for `VmInit` events.
    pub on_vm_init: Option<JvmtiCallback>,
    /// Callback invoked for `VmDeath` events.
    pub on_vm_death: Option<JvmtiCallback>,
}

impl Debug for JvmtiEventCallbacks {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JvmtiEventCallbacks")
            .field("on_event", &self.on_event.is_some())
            .field("on_breakpoint", &self.on_breakpoint.is_some())
            .field("on_single_step", &self.on_single_step.is_some())
            .field("on_method_entry", &self.on_method_entry.is_some())
            .field("on_method_exit", &self.on_method_exit.is_some())
            .field("on_frame_pop", &self.on_frame_pop.is_some())
            .field("on_field_access", &self.on_field_access.is_some())
            .field(
                "on_field_modification",
                &self.on_field_modification.is_some(),
            )
            .field("on_exception", &self.on_exception.is_some())
            .field("on_exception_catch", &self.on_exception_catch.is_some())
            .field("on_class_load", &self.on_class_load.is_some())
            .field("on_class_prepare", &self.on_class_prepare.is_some())
            .field("on_thread_start", &self.on_thread_start.is_some())
            .field("on_thread_end", &self.on_thread_end.is_some())
            .field("on_vm_start", &self.on_vm_start.is_some())
            .field("on_vm_init", &self.on_vm_init.is_some())
            .field("on_vm_death", &self.on_vm_death.is_some())
            .finish()
    }
}

impl JvmtiEventCallbacks {
    /// Creates callbacks with a single catch-all handler.
    #[must_use]
    pub fn with_handler(handler: impl Fn(&JvmtiEventData) + Send + Sync + 'static) -> Self {
        Self {
            on_event: Some(Arc::new(handler)),
            ..Self::default()
        }
    }

    /// Dispatches `event` to the specific callback (if registered) and the catch-all callback.
    pub(crate) fn dispatch(&self, event: &JvmtiEventData) {
        let specific = match event {
            JvmtiEventData::VmStart { .. } => &self.on_vm_start,
            JvmtiEventData::VmInit { .. } => &self.on_vm_init,
            JvmtiEventData::VmDeath => &self.on_vm_death,
            JvmtiEventData::ThreadStart { .. } => &self.on_thread_start,
            JvmtiEventData::ThreadEnd { .. } => &self.on_thread_end,
            JvmtiEventData::ClassLoad { .. } => &self.on_class_load,
            JvmtiEventData::ClassPrepare { .. } => &self.on_class_prepare,
            JvmtiEventData::Breakpoint { .. } => &self.on_breakpoint,
            JvmtiEventData::SingleStep { .. } => &self.on_single_step,
            JvmtiEventData::MethodEntry { .. } => &self.on_method_entry,
            JvmtiEventData::MethodExit { .. } => &self.on_method_exit,
            JvmtiEventData::FramePop { .. } => &self.on_frame_pop,
            JvmtiEventData::FieldAccess { .. } => &self.on_field_access,
            JvmtiEventData::FieldModification { .. } => &self.on_field_modification,
            JvmtiEventData::Exception { .. } => &self.on_exception,
            JvmtiEventData::ExceptionCatch { .. } => &self.on_exception_catch,
            JvmtiEventData::VirtualThreadStart { .. }
            | JvmtiEventData::VirtualThreadEnd { .. }
            | JvmtiEventData::VirtualThreadMount { .. }
            | JvmtiEventData::VirtualThreadUnmount { .. } => &None,
        };
        if let Some(callback) = specific {
            callback(event);
        }
        if let Some(callback) = &self.on_event {
            callback(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_native_event_numbers_have_distinct_notification_bits() {
        let mut enabled = 0;
        for code in 50..=90 {
            if matches!(code, 72 | 77..=79 | 85) {
                assert_eq!(JvmtiEvent::from_code(code), None, "reserved event {code}");
                continue;
            }
            let event = JvmtiEvent::from_code(code).expect("recognized JVMTI event");
            assert_eq!(event as i32, code);
            assert_eq!(event.bit(), 1u64 << (code - 50));
            assert_eq!(enabled & event.bit(), 0, "event {code} shares a bit");
            enabled |= event.bit();
        }
        assert_eq!(JvmtiEvent::from_code(49), None);
        assert_eq!(JvmtiEvent::from_code(91), None);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises JVMTI phases, step states, and all callback dispatch variants"
    )]
    #[tokio::test]
    async fn phase_step_state_and_callback_dispatch_coverage() -> crate::Result<()> {
        assert_eq!(JvmtiPhase::from_u8(1), JvmtiPhase::OnLoad);
        assert_eq!(JvmtiPhase::from_u8(2), JvmtiPhase::Primordial);
        assert_eq!(JvmtiPhase::from_u8(4), JvmtiPhase::Live);
        assert_eq!(JvmtiPhase::from_u8(6), JvmtiPhase::Start);
        assert_eq!(JvmtiPhase::from_u8(8), JvmtiPhase::Dead);

        let mut step_over_min = StepState {
            size: StepSize::Min,
            depth: StepDepth::Over,
            start_depth: 2,
            start_method_ptr: 100,
            start_bci: 4,
            start_line: 10,
            moved: false,
        };
        assert!(!step_over_min.should_fire(2, 100, 4, 10));
        assert!(!step_over_min.should_fire(3, 200, 0, 1));
        assert!(step_over_min.should_fire(2, 100, 5, 10));

        let mut step_into_min = StepState {
            size: StepSize::Min,
            depth: StepDepth::Into,
            start_depth: 2,
            start_method_ptr: 100,
            start_bci: 4,
            start_line: 10,
            moved: true,
        };
        assert!(step_into_min.should_fire(2, 100, 5, 10));

        let (_vm, _thread, class) = crate::test::class().await?;
        let method = class.try_get_method("test", "()V")?;
        let hit_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bump = || {
            let c = Arc::clone(&hit_count);
            Some(Arc::new(move |_: &JvmtiEventData| {
                c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }) as JvmtiCallback)
        };
        let cbs = JvmtiEventCallbacks {
            on_event: bump(),
            on_breakpoint: bump(),
            on_single_step: bump(),
            on_method_entry: bump(),
            on_method_exit: bump(),
            on_frame_pop: bump(),
            on_field_access: bump(),
            on_field_modification: bump(),
            on_exception: bump(),
            on_exception_catch: bump(),
            on_class_load: bump(),
            on_class_prepare: bump(),
            on_thread_start: bump(),
            on_thread_end: bump(),
            on_vm_start: bump(),
            on_vm_init: bump(),
            on_vm_death: bump(),
        };
        assert!(format!("{cbs:?}").contains("JvmtiEventCallbacks"));

        let loc0 = JvmtiLocation {
            class: Arc::clone(&class),
            method: Arc::clone(&method),
            bci: 0,
        };
        let events = vec![
            JvmtiEventData::VmStart { thread_id: 1 },
            JvmtiEventData::VmInit { thread_id: 1 },
            JvmtiEventData::VmDeath,
            JvmtiEventData::ThreadStart {
                thread_id: 1,
                thread_object: Value::Object(None),
            },
            JvmtiEventData::ThreadEnd {
                thread_id: 1,
                thread_object: Value::Object(None),
            },
            JvmtiEventData::ClassLoad {
                thread_id: 1,
                class: Arc::clone(&class),
            },
            JvmtiEventData::ClassPrepare {
                thread_id: 1,
                class: Arc::clone(&class),
            },
            JvmtiEventData::Breakpoint {
                thread_id: 1,
                location: loc0.clone(),
            },
            JvmtiEventData::SingleStep {
                thread_id: 1,
                location: loc0.clone(),
            },
            JvmtiEventData::MethodEntry {
                thread_id: 1,
                class: Arc::clone(&class),
                method: Arc::clone(&method),
            },
            JvmtiEventData::MethodExit {
                thread_id: 1,
                class: Arc::clone(&class),
                method: Arc::clone(&method),
                was_popped_by_exception: false,
                return_value: None,
            },
            JvmtiEventData::FramePop {
                thread_id: 1,
                class: Arc::clone(&class),
                method: Arc::clone(&method),
                was_popped_by_exception: false,
            },
            JvmtiEventData::FieldAccess {
                thread_id: 1,
                location: loc0.clone(),
                field_class: Arc::clone(&class),
                field_name: "f".to_owned(),
                object: None,
            },
            JvmtiEventData::FieldModification {
                thread_id: 1,
                location: loc0.clone(),
                field_class: Arc::clone(&class),
                field_name: "f".to_owned(),
                object: None,
                new_value: Value::Int(1),
            },
            JvmtiEventData::Exception {
                thread_id: 1,
                location: loc0.clone(),
                exception: Value::Object(None),
                catch_location: None,
            },
            JvmtiEventData::ExceptionCatch {
                thread_id: 1,
                location: loc0,
                exception: Value::Object(None),
            },
            JvmtiEventData::VirtualThreadStart {
                carrier_thread_id: 1,
                virtual_thread: Value::Object(None),
            },
            JvmtiEventData::VirtualThreadEnd {
                carrier_thread_id: 1,
                virtual_thread: Value::Object(None),
            },
            JvmtiEventData::VirtualThreadMount {
                carrier_thread_id: 1,
                virtual_thread: Value::Object(None),
                hide: false,
            },
            JvmtiEventData::VirtualThreadUnmount {
                carrier_thread_id: 1,
                virtual_thread: Value::Object(None),
                hide: false,
            },
        ];
        for ev in &events {
            let _ = ev.event_kind();
            cbs.dispatch(ev);
        }
        assert!(hit_count.load(std::sync::atomic::Ordering::Relaxed) >= events.len());
        Ok(())
    }
}
