//! JDWP event request modifiers, decoded event variants, and composite event batches.

use super::constants::{ClassStatus, EventKind, StepDepth, StepSize, SuspendPolicy, TypeTag};
use super::value::{Location, TaggedObjectId, TaggedValue};

/// Filter modifier attached to an `EventRequest.Set` command (all 13 standard JDWP modifiers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventModifier {
    /// Limit event reporting to the `count`-th occurrence (`modKind = 1`).
    Count {
        /// Number of occurrences before firing.
        count: i32,
    },
    /// Reserved conditional expression modifier (`modKind = 2`).
    Conditional {
        /// Expression identifier.
        expr_id: i32,
    },
    /// Restrict events to a specific thread (`modKind = 3`).
    ThreadOnly {
        /// Target thread ID.
        thread: u64,
    },
    /// Restrict events to a specific reference type (`modKind = 4`).
    ClassOnly {
        /// Reference type ID.
        clazz: u64,
    },
    /// Restrict events to classes matching a wildcard pattern (`modKind = 5`).
    ClassMatch {
        /// Class name pattern with optional leading or trailing `*`.
        class_pattern: String,
    },
    /// Exclude events from classes matching a wildcard pattern (`modKind = 6`).
    ClassExclude {
        /// Class name pattern with optional leading or trailing `*`.
        class_pattern: String,
    },
    /// Restrict events to a specific bytecode [`Location`] (`modKind = 7`).
    LocationOnly {
        /// Target bytecode location.
        location: Location,
    },
    /// Restrict exception events by class and caught/uncaught status (`modKind = 8`).
    ExceptionOnly {
        /// Exception reference type ID, or `0` to match all throwables.
        exception_or_null: u64,
        /// Whether caught exceptions are reported.
        caught: bool,
        /// Whether uncaught exceptions are reported.
        uncaught: bool,
    },
    /// Restrict field watchpoint events to a specific declaring type and field (`modKind = 9`).
    FieldOnly {
        /// Declaring reference type ID.
        declaring: u64,
        /// Field ID.
        field_id: u64,
    },
    /// Configure a single-step request (`modKind = 10`).
    Step {
        /// Thread to step.
        thread: u64,
        /// Step granularity (`Min` or `Line`).
        size: StepSize,
        /// Step depth (`Into`, `Over`, or `Out`).
        depth: StepDepth,
    },
    /// Restrict events to a specific receiver object instance (`modKind = 11`).
    InstanceOnly {
        /// Receiver object ID.
        instance: u64,
    },
    /// Restrict `ClassPrepare` events by source file name pattern (`modKind = 12`).
    SourceNameMatch {
        /// Source file name pattern.
        source_name_pattern: String,
    },
    /// Restrict thread/step/breakpoint events to platform threads only (`modKind = 13`).
    PlatformThreadsOnly,
}

/// An individual event decoded from an `Event.Composite` (64, 100) packet.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Target VM started (`VM_START`).
    VmStart {
        /// Request ID (`0` for unsolicited startup event).
        request_id: i32,
        /// Initial thread ID.
        thread: u64,
    },
    /// Single step completed (`SINGLE_STEP`).
    SingleStep {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Thread that completed the step.
        thread: u64,
        /// Current execution location.
        location: Location,
    },
    /// Breakpoint hit (`BREAKPOINT`).
    Breakpoint {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Thread that hit the breakpoint.
        thread: u64,
        /// Breakpoint location.
        location: Location,
    },
    /// Method entered (`METHOD_ENTRY`).
    MethodEntry {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Executing thread.
        thread: u64,
        /// Entry location.
        location: Location,
    },
    /// Method exited (`METHOD_EXIT`).
    MethodExit {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Executing thread.
        thread: u64,
        /// Exit location.
        location: Location,
    },
    /// Method exited with its return value (`METHOD_EXIT_WITH_RETURN_VALUE`).
    MethodExitWithReturnValue {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Executing thread.
        thread: u64,
        /// Exit location.
        location: Location,
        /// Returned value.
        value: TaggedValue,
    },
    /// Thread attempting to enter a contended monitor (`MONITOR_CONTENDED_ENTER`).
    MonitorContendedEnter {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Contending thread.
        thread: u64,
        /// Monitor object.
        object: TaggedObjectId,
        /// Execution location.
        location: Location,
    },
    /// Thread entered a contended monitor (`MONITOR_CONTENDED_ENTERED`).
    MonitorContendedEntered {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Thread that acquired the monitor.
        thread: u64,
        /// Monitor object.
        object: TaggedObjectId,
        /// Execution location.
        location: Location,
    },
    /// Thread about to wait on a monitor (`MONITOR_WAIT`).
    MonitorWait {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Waiting thread.
        thread: u64,
        /// Monitor object.
        object: TaggedObjectId,
        /// Execution location.
        location: Location,
        /// Timeout in milliseconds (`0` for indefinite).
        timeout: i64,
    },
    /// Thread finished waiting on a monitor (`MONITOR_WAITED`).
    MonitorWaited {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Waiting thread.
        thread: u64,
        /// Monitor object.
        object: TaggedObjectId,
        /// Execution location.
        location: Location,
        /// Whether the wait timed out.
        timed_out: bool,
    },
    /// Exception thrown (`EXCEPTION`).
    Exception {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Thread throwing the exception.
        thread: u64,
        /// Throw site location.
        location: Location,
        /// Thrown exception object.
        exception: TaggedObjectId,
        /// Catch site location (`class_id == 0` when uncaught).
        catch_location: Location,
    },
    /// Thread started (`THREAD_START`).
    ThreadStart {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Started thread ID.
        thread: u64,
    },
    /// Thread terminated (`THREAD_DEATH`).
    ThreadDeath {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Terminated thread ID.
        thread: u64,
    },
    /// Class prepared (`CLASS_PREPARE`).
    ClassPrepare {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Thread preparing the class.
        thread: u64,
        /// Type tag (class or interface).
        ref_type_tag: TypeTag,
        /// Prepared reference type ID.
        type_id: u64,
        /// JNI type signature (e.g. `Lcom/example/Main;`).
        signature: String,
        /// Class status flags.
        status: ClassStatus,
    },
    /// Class unloaded (`CLASS_UNLOAD`).
    ClassUnload {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// JNI type signature of the unloaded class.
        signature: String,
    },
    /// Field read watchpoint triggered (`FIELD_ACCESS`).
    FieldAccess {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Accessing thread.
        thread: u64,
        /// Access site location.
        location: Location,
        /// Declaring type tag.
        ref_type_tag: TypeTag,
        /// Declaring reference type ID.
        type_id: u64,
        /// Accessed field ID.
        field_id: u64,
        /// Receiver object (`object_id == 0` for static fields).
        object: TaggedObjectId,
    },
    /// Field write watchpoint triggered (`FIELD_MODIFICATION`).
    FieldModification {
        /// Matching `EventRequest` ID.
        request_id: i32,
        /// Modifying thread.
        thread: u64,
        /// Modification site location.
        location: Location,
        /// Declaring type tag.
        ref_type_tag: TypeTag,
        /// Declaring reference type ID.
        type_id: u64,
        /// Modified field ID.
        field_id: u64,
        /// Receiver object (`object_id == 0` for static fields).
        object: TaggedObjectId,
        /// New value about to be assigned to the field.
        value_to_be: TaggedValue,
    },
    /// Target VM terminated (`VM_DEATH`).
    VmDeath {
        /// Request ID (`0` for unsolicited shutdown event).
        request_id: i32,
    },
}

impl Event {
    /// Returns the [`EventKind`] corresponding to this event variant.
    #[must_use]
    pub fn kind(&self) -> EventKind {
        match self {
            Self::VmStart { .. } => EventKind::VmStart,
            Self::SingleStep { .. } => EventKind::SingleStep,
            Self::Breakpoint { .. } => EventKind::Breakpoint,
            Self::MethodEntry { .. } => EventKind::MethodEntry,
            Self::MethodExit { .. } => EventKind::MethodExit,
            Self::MethodExitWithReturnValue { .. } => EventKind::MethodExitWithReturnValue,
            Self::MonitorContendedEnter { .. } => EventKind::MonitorContendedEnter,
            Self::MonitorContendedEntered { .. } => EventKind::MonitorContendedEntered,
            Self::MonitorWait { .. } => EventKind::MonitorWait,
            Self::MonitorWaited { .. } => EventKind::MonitorWaited,
            Self::Exception { .. } => EventKind::Exception,
            Self::ThreadStart { .. } => EventKind::ThreadStart,
            Self::ThreadDeath { .. } => EventKind::ThreadDeath,
            Self::ClassPrepare { .. } => EventKind::ClassPrepare,
            Self::ClassUnload { .. } => EventKind::ClassUnload,
            Self::FieldAccess { .. } => EventKind::FieldAccess,
            Self::FieldModification { .. } => EventKind::FieldModification,
            Self::VmDeath { .. } => EventKind::VmDeath,
        }
    }

    /// Returns the thread ID associated with this event, if any.
    #[must_use]
    pub fn thread_id(&self) -> Option<u64> {
        match *self {
            Self::VmStart { thread, .. }
            | Self::SingleStep { thread, .. }
            | Self::Breakpoint { thread, .. }
            | Self::MethodEntry { thread, .. }
            | Self::MethodExit { thread, .. }
            | Self::MethodExitWithReturnValue { thread, .. }
            | Self::MonitorContendedEnter { thread, .. }
            | Self::MonitorContendedEntered { thread, .. }
            | Self::MonitorWait { thread, .. }
            | Self::MonitorWaited { thread, .. }
            | Self::Exception { thread, .. }
            | Self::ThreadStart { thread, .. }
            | Self::ThreadDeath { thread, .. }
            | Self::ClassPrepare { thread, .. }
            | Self::FieldAccess { thread, .. }
            | Self::FieldModification { thread, .. } => Some(thread),
            Self::ClassUnload { .. } | Self::VmDeath { .. } => None,
        }
    }

    /// Returns the request ID associated with this event.
    #[must_use]
    pub fn request_id(&self) -> i32 {
        match *self {
            Self::VmStart { request_id, .. }
            | Self::SingleStep { request_id, .. }
            | Self::Breakpoint { request_id, .. }
            | Self::MethodEntry { request_id, .. }
            | Self::MethodExit { request_id, .. }
            | Self::MethodExitWithReturnValue { request_id, .. }
            | Self::MonitorContendedEnter { request_id, .. }
            | Self::MonitorContendedEntered { request_id, .. }
            | Self::MonitorWait { request_id, .. }
            | Self::MonitorWaited { request_id, .. }
            | Self::Exception { request_id, .. }
            | Self::ThreadStart { request_id, .. }
            | Self::ThreadDeath { request_id, .. }
            | Self::ClassPrepare { request_id, .. }
            | Self::ClassUnload { request_id, .. }
            | Self::FieldAccess { request_id, .. }
            | Self::FieldModification { request_id, .. }
            | Self::VmDeath { request_id } => request_id,
        }
    }
}

/// A batch of simultaneous JDWP events delivered in an `Event.Composite` packet.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositeEvent {
    /// Suspension policy applied by the VM for this event batch.
    pub suspend_policy: SuspendPolicy,
    /// Events reported in this composite packet.
    pub events: Vec<Event>,
}
