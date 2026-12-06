//! Public data types and defaults for [`super::DebugSession`].

use crate::protocol::{EventKind, Location, SuspendPolicy, TaggedValue};
use std::fmt;

/// Default `OpenJDK` `jdb` step/trace class exclusion patterns.
pub const DEFAULT_EXCLUDES: &[&str] =
    &["java.*", "javax.*", "sun.*", "com.sun.*", "jdk.internal.*"];

/// Target specification for a breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreakpointTarget {
    /// Breakpoint at a 1-based source line number within a class.
    Line {
        /// Fully qualified class name (e.g. `com.example.Main`).
        class_name: String,
        /// 1-based source line number.
        line: i32,
    },
    /// Breakpoint at the entry of a method (optionally disambiguated by argument type names).
    Method {
        /// Fully qualified class name.
        class_name: String,
        /// Method name (`<init>` for constructors).
        method_name: String,
        /// Optional parameter type names for overload disambiguation.
        arg_types: Option<Vec<String>>,
    },
}

impl BreakpointTarget {
    /// Returns the target class name.
    #[must_use]
    pub fn class_name(&self) -> &str {
        match self {
            Self::Line { class_name, .. } | Self::Method { class_name, .. } => class_name,
        }
    }
}

impl fmt::Display for BreakpointTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line { class_name, line } => write!(f, "{class_name}:{line}"),
            Self::Method {
                class_name,
                method_name,
                arg_types: None,
            } => write!(f, "{class_name}.{method_name}"),
            Self::Method {
                class_name,
                method_name,
                arg_types: Some(args),
            } => write!(f, "{class_name}.{method_name}({})", args.join(",")),
        }
    }
}

/// Options controlling breakpoint suspension and thread filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakpointOptions {
    /// Suspension policy applied when the breakpoint hits (default [`SuspendPolicy::All`]).
    pub suspend_policy: SuspendPolicy,
    /// Optional thread ID filter (`ThreadOnly`).
    pub thread_id: Option<u64>,
}

impl Default for BreakpointOptions {
    fn default() -> Self {
        Self {
            suspend_policy: SuspendPolicy::All,
            thread_id: None,
        }
    }
}

/// Outcome returned when setting a breakpoint, watchpoint, or exception catch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    /// Installed immediately on the loaded class.
    Active,
    /// Class is not yet loaded; deferred via `CLASS_PREPARE`.
    Deferred,
}

/// Tracked breakpoint record owned by [`super::DebugSession`].
#[derive(Debug, Clone)]
pub struct BreakpointEntry {
    /// Breakpoint target specification.
    pub target: BreakpointTarget,
    /// Suspension and thread options.
    pub options: BreakpointOptions,
    /// Installed JDWP `EventKind::Breakpoint` request IDs.
    pub request_ids: Vec<i32>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether the breakpoint has been resolved to concrete bytecode location(s).
    pub resolved: bool,
}

/// Field watchpoint mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    /// Watch field reads (`FIELD_ACCESS`).
    Access,
    /// Watch field writes (`FIELD_MODIFICATION`).
    Modification,
    /// Watch both reads and writes.
    All,
}

impl WatchKind {
    pub(crate) fn requests(self) -> &'static [(Self, EventKind)] {
        match self {
            Self::Access => &[(Self::Access, EventKind::FieldAccess)],
            Self::Modification => &[(Self::Modification, EventKind::FieldModification)],
            Self::All => &[
                (Self::Access, EventKind::FieldAccess),
                (Self::Modification, EventKind::FieldModification),
            ],
        }
    }

    pub(crate) fn without(self, removed: Self) -> Option<Self> {
        match (self, removed) {
            (_, Self::All)
            | (Self::Access, Self::Access)
            | (Self::Modification, Self::Modification) => None,
            (Self::All, Self::Access) => Some(Self::Modification),
            (Self::All, Self::Modification) => Some(Self::Access),
            _ => Some(self),
        }
    }
}

/// Tracked field watchpoint record.
#[derive(Debug, Clone)]
pub struct WatchpointEntry {
    /// Declaring class name.
    pub class_name: String,
    /// Field name.
    pub field_name: String,
    /// Access, modification, or both.
    pub kind: WatchKind,
    /// Installed JDWP `(EventKind, request_id)` pairs.
    pub request_ids: Vec<(EventKind, i32)>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether resolved to a loaded class/field.
    pub resolved: bool,
}

/// Tracked exception catch record.
#[derive(Debug, Clone)]
pub struct ExceptionCatchEntry {
    /// Exception class name or pattern (`*` for all throwables).
    pub class_pattern: String,
    /// Catch caught exceptions.
    pub caught: bool,
    /// Catch uncaught exceptions.
    pub uncaught: bool,
    /// Installed JDWP `EventKind::Exception` request IDs.
    pub request_ids: Vec<i32>,
    /// Pending `CLASS_PREPARE` request ID if deferred.
    pub class_prepare_request_id: Option<i32>,
    /// Whether active on the target VM.
    pub resolved: bool,
}

/// Local variable snapshot in the selected stack frame.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalVariable {
    /// Variable name.
    pub name: String,
    /// JNI type signature.
    pub signature: String,
    /// Local slot index.
    pub slot: i32,
    /// Whether this local is a method parameter.
    pub is_arg: bool,
    /// Current runtime value.
    pub value: TaggedValue,
}

/// Summary of processing one or more JDWP [`crate::protocol::CompositeEvent`] batches.
#[derive(Debug, Clone, Default)]
pub struct ProcessedEvents {
    /// Human-readable event status lines (`OpenJDK` `jdb` style).
    pub messages: Vec<String>,
    /// Whether the target VM is now suspended for user interaction.
    pub stopped: bool,
    /// Whether the event batch only resolved internal deferred requests and should auto-resume.
    pub auto_resume: bool,
    /// Whether a `VM_DEATH` event was observed.
    pub vm_exited: bool,
    /// Location of the primary stopping event, if any.
    pub location: Option<Location>,
}
