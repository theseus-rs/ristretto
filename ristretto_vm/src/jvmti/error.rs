//! JVMTI error codes and result alias.

use std::fmt::{self, Display, Formatter};

/// Standard JVMTI error codes (`jvmtiError`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JvmtiError {
    /// No error occurred (`JVMTI_ERROR_NONE`).
    None = 0,
    /// Invalid thread (`JVMTI_ERROR_INVALID_THREAD`).
    InvalidThread = 10,
    /// Invalid thread group (`JVMTI_ERROR_INVALID_THREAD_GROUP`).
    InvalidThreadGroup = 11,
    /// Invalid priority (`JVMTI_ERROR_INVALID_PRIORITY`).
    InvalidPriority = 12,
    /// Thread is not suspended (`JVMTI_ERROR_THREAD_NOT_SUSPENDED`).
    ThreadNotSuspended = 13,
    /// Thread is already suspended (`JVMTI_ERROR_THREAD_SUSPENDED`).
    ThreadSuspended = 14,
    /// Thread is not alive (`JVMTI_ERROR_THREAD_NOT_ALIVE`).
    ThreadNotAlive = 15,
    /// Invalid object (`JVMTI_ERROR_INVALID_OBJECT`).
    InvalidObject = 20,
    /// Invalid class (`JVMTI_ERROR_INVALID_CLASS`).
    InvalidClass = 21,
    /// Class has not been prepared (`JVMTI_ERROR_CLASS_NOT_PREPARED`).
    ClassNotPrepared = 22,
    /// Invalid method identifier (`JVMTI_ERROR_INVALID_METHODID`).
    InvalidMethodId = 23,
    /// Invalid bytecode location (`JVMTI_ERROR_INVALID_LOCATION`).
    InvalidLocation = 24,
    /// Invalid field identifier (`JVMTI_ERROR_INVALID_FIELDID`).
    InvalidFieldId = 25,
    /// Invalid module (`JVMTI_ERROR_INVALID_MODULE`).
    InvalidModule = 26,
    /// No more frames on the stack (`JVMTI_ERROR_NO_MORE_FRAMES`).
    NoMoreFrames = 31,
    /// Frame is opaque and cannot be inspected or popped (`JVMTI_ERROR_OPAQUE_FRAME`).
    OpaqueFrame = 32,
    /// Variable value type mismatch (`JVMTI_ERROR_TYPE_MISMATCH`).
    TypeMismatch = 34,
    /// Invalid local variable slot (`JVMTI_ERROR_INVALID_SLOT`).
    InvalidSlot = 35,
    /// Duplicate item (e.g. breakpoint or watch already set) (`JVMTI_ERROR_DUPLICATE`).
    Duplicate = 40,
    /// Item not found (`JVMTI_ERROR_NOT_FOUND`).
    NotFound = 41,
    /// Invalid raw monitor (`JVMTI_ERROR_INVALID_MONITOR`).
    InvalidMonitor = 50,
    /// Thread does not own the raw monitor (`JVMTI_ERROR_NOT_MONITOR_OWNER`).
    NotMonitorOwner = 51,
    /// Wait was interrupted (`JVMTI_ERROR_INTERRUPT`).
    Interrupt = 52,
    /// Malformed class file bytes (`JVMTI_ERROR_INVALID_CLASS_FORMAT`).
    InvalidClassFormat = 60,
    /// Circular class definition (`JVMTI_ERROR_CIRCULAR_CLASS_DEFINITION`).
    CircularClassDefinition = 61,
    /// Class failed bytecode verification (`JVMTI_ERROR_FAILS_VERIFICATION`).
    FailsVerification = 62,
    /// Redefinition attempted to add a method (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_ADDED`).
    UnsupportedRedefinitionMethodAdded = 63,
    /// Redefinition attempted to change fields (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_SCHEMA_CHANGED`).
    UnsupportedRedefinitionSchemaChanged = 64,
    /// Thread state was modified inconsistently (`JVMTI_ERROR_INVALID_TYPESTATE`).
    InvalidTypestate = 65,
    /// Redefinition attempted to change hierarchy (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_HIERARCHY_CHANGED`).
    UnsupportedRedefinitionHierarchyChanged = 66,
    /// Redefinition attempted to delete a method (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_DELETED`).
    UnsupportedRedefinitionMethodDeleted = 67,
    /// Unsupported class file version (`JVMTI_ERROR_UNSUPPORTED_VERSION`).
    UnsupportedVersion = 68,
    /// Class names do not match during redefinition (`JVMTI_ERROR_NAMES_DONT_MATCH`).
    NamesDontMatch = 69,
    /// Redefinition changed class modifiers (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_CLASS_MODIFIERS_CHANGED`).
    UnsupportedRedefinitionClassModifiersChanged = 70,
    /// Redefinition changed method modifiers (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_MODIFIERS_CHANGED`).
    UnsupportedRedefinitionMethodModifiersChanged = 71,
    /// Redefinition changed a class attribute (`JVMTI_ERROR_UNSUPPORTED_REDEFINITION_CLASS_ATTRIBUTE_CHANGED`).
    UnsupportedRedefinitionClassAttributeChanged = 72,
    /// The requested operation is unsupported (`JVMTI_ERROR_UNSUPPORTED_OPERATION`).
    UnsupportedOperation = 73,
    /// Class cannot be modified (`JVMTI_ERROR_UNMODIFIABLE_CLASS`).
    UnmodifiableClass = 79,
    /// Module cannot be modified (`JVMTI_ERROR_UNMODIFIABLE_MODULE`).
    UnmodifiableModule = 80,
    /// Requested capability or feature is not available (`JVMTI_ERROR_NOT_AVAILABLE`).
    NotAvailable = 98,
    /// Environment does not possess the required capability (`JVMTI_ERROR_MUST_POSSESS_CAPABILITY`).
    MustPossessCapability = 99,
    /// Unexpected null pointer argument (`JVMTI_ERROR_NULL_POINTER`).
    NullPointer = 100,
    /// Requested debug information is absent (`JVMTI_ERROR_ABSENT_INFORMATION`).
    AbsentInformation = 101,
    /// Invalid event type (`JVMTI_ERROR_INVALID_EVENT_TYPE`).
    InvalidEventType = 102,
    /// Illegal argument (`JVMTI_ERROR_ILLEGAL_ARGUMENT`).
    IllegalArgument = 103,
    /// Information is unavailable for a native method (`JVMTI_ERROR_NATIVE_METHOD`).
    NativeMethod = 104,
    /// The class loader does not support the requested operation (`JVMTI_ERROR_CLASS_LOADER_UNSUPPORTED`).
    ClassLoaderUnsupported = 106,
    /// Out of memory (`JVMTI_ERROR_OUT_OF_MEMORY`).
    OutOfMemory = 110,
    /// Access denied (`JVMTI_ERROR_ACCESS_DENIED`).
    AccessDenied = 111,
    /// Function not valid in the current JVMTI phase (`JVMTI_ERROR_WRONG_PHASE`).
    WrongPhase = 112,
    /// Internal VM error (`JVMTI_ERROR_INTERNAL`).
    Internal = 113,
    /// Current thread is not attached to the VM (`JVMTI_ERROR_UNATTACHED_THREAD`).
    UnattachedThread = 115,
    /// JVMTI environment is no longer valid (`JVMTI_ERROR_INVALID_ENVIRONMENT`).
    InvalidEnvironment = 116,
}

impl JvmtiError {
    /// Returns the numeric `jvmtiError` code.
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }

    /// Returns the symbolic JVMTI error constant name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "JVMTI_ERROR_NONE",
            Self::InvalidThread => "JVMTI_ERROR_INVALID_THREAD",
            Self::InvalidThreadGroup => "JVMTI_ERROR_INVALID_THREAD_GROUP",
            Self::InvalidPriority => "JVMTI_ERROR_INVALID_PRIORITY",
            Self::ThreadNotSuspended => "JVMTI_ERROR_THREAD_NOT_SUSPENDED",
            Self::ThreadSuspended => "JVMTI_ERROR_THREAD_SUSPENDED",
            Self::ThreadNotAlive => "JVMTI_ERROR_THREAD_NOT_ALIVE",
            Self::InvalidObject => "JVMTI_ERROR_INVALID_OBJECT",
            Self::InvalidClass => "JVMTI_ERROR_INVALID_CLASS",
            Self::ClassNotPrepared => "JVMTI_ERROR_CLASS_NOT_PREPARED",
            Self::InvalidMethodId => "JVMTI_ERROR_INVALID_METHODID",
            Self::InvalidLocation => "JVMTI_ERROR_INVALID_LOCATION",
            Self::InvalidFieldId => "JVMTI_ERROR_INVALID_FIELDID",
            Self::InvalidModule => "JVMTI_ERROR_INVALID_MODULE",
            Self::NoMoreFrames => "JVMTI_ERROR_NO_MORE_FRAMES",
            Self::OpaqueFrame => "JVMTI_ERROR_OPAQUE_FRAME",
            Self::TypeMismatch => "JVMTI_ERROR_TYPE_MISMATCH",
            Self::InvalidSlot => "JVMTI_ERROR_INVALID_SLOT",
            Self::Duplicate => "JVMTI_ERROR_DUPLICATE",
            Self::NotFound => "JVMTI_ERROR_NOT_FOUND",
            Self::InvalidMonitor => "JVMTI_ERROR_INVALID_MONITOR",
            Self::NotMonitorOwner => "JVMTI_ERROR_NOT_MONITOR_OWNER",
            Self::Interrupt => "JVMTI_ERROR_INTERRUPT",
            Self::InvalidClassFormat => "JVMTI_ERROR_INVALID_CLASS_FORMAT",
            Self::CircularClassDefinition => "JVMTI_ERROR_CIRCULAR_CLASS_DEFINITION",
            Self::FailsVerification => "JVMTI_ERROR_FAILS_VERIFICATION",
            Self::UnsupportedRedefinitionMethodAdded => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_ADDED"
            }
            Self::UnsupportedRedefinitionSchemaChanged => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_SCHEMA_CHANGED"
            }
            Self::InvalidTypestate => "JVMTI_ERROR_INVALID_TYPESTATE",
            Self::UnsupportedRedefinitionHierarchyChanged => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_HIERARCHY_CHANGED"
            }
            Self::UnsupportedRedefinitionMethodDeleted => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_DELETED"
            }
            Self::UnsupportedVersion => "JVMTI_ERROR_UNSUPPORTED_VERSION",
            Self::NamesDontMatch => "JVMTI_ERROR_NAMES_DONT_MATCH",
            Self::UnsupportedRedefinitionClassModifiersChanged => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_CLASS_MODIFIERS_CHANGED"
            }
            Self::UnsupportedRedefinitionMethodModifiersChanged => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_METHOD_MODIFIERS_CHANGED"
            }
            Self::UnsupportedRedefinitionClassAttributeChanged => {
                "JVMTI_ERROR_UNSUPPORTED_REDEFINITION_CLASS_ATTRIBUTE_CHANGED"
            }
            Self::UnsupportedOperation => "JVMTI_ERROR_UNSUPPORTED_OPERATION",
            Self::UnmodifiableClass => "JVMTI_ERROR_UNMODIFIABLE_CLASS",
            Self::UnmodifiableModule => "JVMTI_ERROR_UNMODIFIABLE_MODULE",
            Self::NotAvailable => "JVMTI_ERROR_NOT_AVAILABLE",
            Self::MustPossessCapability => "JVMTI_ERROR_MUST_POSSESS_CAPABILITY",
            Self::NullPointer => "JVMTI_ERROR_NULL_POINTER",
            Self::AbsentInformation => "JVMTI_ERROR_ABSENT_INFORMATION",
            Self::InvalidEventType => "JVMTI_ERROR_INVALID_EVENT_TYPE",
            Self::IllegalArgument => "JVMTI_ERROR_ILLEGAL_ARGUMENT",
            Self::NativeMethod => "JVMTI_ERROR_NATIVE_METHOD",
            Self::ClassLoaderUnsupported => "JVMTI_ERROR_CLASS_LOADER_UNSUPPORTED",
            Self::OutOfMemory => "JVMTI_ERROR_OUT_OF_MEMORY",
            Self::AccessDenied => "JVMTI_ERROR_ACCESS_DENIED",
            Self::WrongPhase => "JVMTI_ERROR_WRONG_PHASE",
            Self::Internal => "JVMTI_ERROR_INTERNAL",
            Self::UnattachedThread => "JVMTI_ERROR_UNATTACHED_THREAD",
            Self::InvalidEnvironment => "JVMTI_ERROR_INVALID_ENVIRONMENT",
        }
    }

    /// Converts a numeric `jvmtiError` code to [`JvmtiError`], if recognized.
    #[must_use]
    pub const fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::None),
            10 => Some(Self::InvalidThread),
            11 => Some(Self::InvalidThreadGroup),
            12 => Some(Self::InvalidPriority),
            13 => Some(Self::ThreadNotSuspended),
            14 => Some(Self::ThreadSuspended),
            15 => Some(Self::ThreadNotAlive),
            20 => Some(Self::InvalidObject),
            21 => Some(Self::InvalidClass),
            22 => Some(Self::ClassNotPrepared),
            23 => Some(Self::InvalidMethodId),
            24 => Some(Self::InvalidLocation),
            25 => Some(Self::InvalidFieldId),
            26 => Some(Self::InvalidModule),
            31 => Some(Self::NoMoreFrames),
            32 => Some(Self::OpaqueFrame),
            34 => Some(Self::TypeMismatch),
            35 => Some(Self::InvalidSlot),
            40 => Some(Self::Duplicate),
            41 => Some(Self::NotFound),
            50 => Some(Self::InvalidMonitor),
            51 => Some(Self::NotMonitorOwner),
            52 => Some(Self::Interrupt),
            60 => Some(Self::InvalidClassFormat),
            61 => Some(Self::CircularClassDefinition),
            62 => Some(Self::FailsVerification),
            63 => Some(Self::UnsupportedRedefinitionMethodAdded),
            64 => Some(Self::UnsupportedRedefinitionSchemaChanged),
            65 => Some(Self::InvalidTypestate),
            66 => Some(Self::UnsupportedRedefinitionHierarchyChanged),
            67 => Some(Self::UnsupportedRedefinitionMethodDeleted),
            68 => Some(Self::UnsupportedVersion),
            69 => Some(Self::NamesDontMatch),
            70 => Some(Self::UnsupportedRedefinitionClassModifiersChanged),
            71 => Some(Self::UnsupportedRedefinitionMethodModifiersChanged),
            72 => Some(Self::UnsupportedRedefinitionClassAttributeChanged),
            73 => Some(Self::UnsupportedOperation),
            79 => Some(Self::UnmodifiableClass),
            80 => Some(Self::UnmodifiableModule),
            98 => Some(Self::NotAvailable),
            99 => Some(Self::MustPossessCapability),
            100 => Some(Self::NullPointer),
            101 => Some(Self::AbsentInformation),
            102 => Some(Self::InvalidEventType),
            103 => Some(Self::IllegalArgument),
            104 => Some(Self::NativeMethod),
            106 => Some(Self::ClassLoaderUnsupported),
            110 => Some(Self::OutOfMemory),
            111 => Some(Self::AccessDenied),
            112 => Some(Self::WrongPhase),
            113 => Some(Self::Internal),
            115 => Some(Self::UnattachedThread),
            116 => Some(Self::InvalidEnvironment),
            _ => None,
        }
    }
}

impl Display for JvmtiError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl std::error::Error for JvmtiError {}

/// Convenience result alias for JVMTI operations.
pub type JvmtiResult<T> = Result<T, JvmtiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_and_round_trip() {
        assert_eq!(format!("{}", JvmtiError::None), "JVMTI_ERROR_NONE");
        assert_eq!(
            format!("{}", JvmtiError::InvalidEnvironment),
            "JVMTI_ERROR_INVALID_ENVIRONMENT"
        );
        assert_eq!(JvmtiError::from_code(0), Some(JvmtiError::None));
        assert_eq!(JvmtiError::from_code(999), None);
    }
}
