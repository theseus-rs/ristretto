//! JDWP protocol constants, command sets, error codes, type tags, and status enums.

use crate::error::{Error, Result};
use std::fmt;

/// Standard JDWP command set identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CommandSet {
    /// `VirtualMachine` command set (1).
    VirtualMachine = 1,
    /// `ReferenceType` command set (2).
    ReferenceType = 2,
    /// `ClassType` command set (3).
    ClassType = 3,
    /// `ArrayType` command set (4).
    ArrayType = 4,
    /// `InterfaceType` command set (5).
    InterfaceType = 5,
    /// `Method` command set (6).
    Method = 6,
    /// `Field` command set (8).
    Field = 8,
    /// `ObjectReference` command set (9).
    ObjectReference = 9,
    /// `StringReference` command set (10).
    StringReference = 10,
    /// `ThreadReference` command set (11).
    ThreadReference = 11,
    /// `ThreadGroupReference` command set (12).
    ThreadGroupReference = 12,
    /// `ArrayReference` command set (13).
    ArrayReference = 13,
    /// `ClassLoaderReference` command set (14).
    ClassLoaderReference = 14,
    /// `EventRequest` command set (15).
    EventRequest = 15,
    /// `StackFrame` command set (16).
    StackFrame = 16,
    /// `ClassObjectReference` command set (17).
    ClassObjectReference = 17,
    /// `ModuleReference` command set (18).
    ModuleReference = 18,
    /// `Event` command set (64).
    Event = 64,
}

impl CommandSet {
    /// Returns the numeric JDWP command set byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Converts a wire byte into a known [`CommandSet`].
    #[must_use]
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::VirtualMachine),
            2 => Some(Self::ReferenceType),
            3 => Some(Self::ClassType),
            4 => Some(Self::ArrayType),
            5 => Some(Self::InterfaceType),
            6 => Some(Self::Method),
            8 => Some(Self::Field),
            9 => Some(Self::ObjectReference),
            10 => Some(Self::StringReference),
            11 => Some(Self::ThreadReference),
            12 => Some(Self::ThreadGroupReference),
            13 => Some(Self::ArrayReference),
            14 => Some(Self::ClassLoaderReference),
            15 => Some(Self::EventRequest),
            16 => Some(Self::StackFrame),
            17 => Some(Self::ClassObjectReference),
            18 => Some(Self::ModuleReference),
            64 => Some(Self::Event),
            _ => None,
        }
    }
}

impl fmt::Display for CommandSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::VirtualMachine => "VirtualMachine",
            Self::ReferenceType => "ReferenceType",
            Self::ClassType => "ClassType",
            Self::ArrayType => "ArrayType",
            Self::InterfaceType => "InterfaceType",
            Self::Method => "Method",
            Self::Field => "Field",
            Self::ObjectReference => "ObjectReference",
            Self::StringReference => "StringReference",
            Self::ThreadReference => "ThreadReference",
            Self::ThreadGroupReference => "ThreadGroupReference",
            Self::ArrayReference => "ArrayReference",
            Self::ClassLoaderReference => "ClassLoaderReference",
            Self::EventRequest => "EventRequest",
            Self::StackFrame => "StackFrame",
            Self::ClassObjectReference => "ClassObjectReference",
            Self::ModuleReference => "ModuleReference",
            Self::Event => "Event",
        };
        f.write_str(name)
    }
}

/// Standard JDWP reply error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// No error (0).
    None,
    /// Passed thread is null, is not a valid thread, or has exited (10).
    InvalidThread,
    /// Thread group is invalid (11).
    InvalidThreadGroup,
    /// Invalid priority (12).
    InvalidPriority,
    /// Specified thread has not been suspended by an event (13).
    ThreadNotSuspended,
    /// Thread already suspended (14).
    ThreadSuspended,
    /// Thread has not been started or is now dead (15).
    ThreadNotAlive,
    /// Reference is not a valid object (20).
    InvalidObject,
    /// Reference type is not valid (21).
    InvalidClass,
    /// Class has been loaded but not yet prepared (22).
    ClassNotPrepared,
    /// Invalid method ID (23).
    InvalidMethodId,
    /// Invalid location (24).
    InvalidLocation,
    /// Invalid field ID (25).
    InvalidFieldId,
    /// Invalid frame ID (30).
    InvalidFrameId,
    /// No more frames on the call stack (31).
    NoMoreFrames,
    /// Information about the frame is unavailable (32).
    OpaqueFrame,
    /// Operation can only be performed on the current frame (33).
    NotCurrentFrame,
    /// Variable is not an appropriate type for the function used (34).
    TypeMismatch,
    /// Invalid local variable slot (35).
    InvalidSlot,
    /// Item already set (40).
    Duplicate,
    /// Desired element not found (41).
    NotFound,
    /// Invalid monitor (50).
    InvalidMonitor,
    /// Thread does not own the monitor (51).
    NotMonitorOwner,
    /// Call has been interrupted before completion (52).
    Interrupt,
    /// Class file format is invalid (60).
    InvalidClassFormat,
    /// Circularity detected while initializing a class (61).
    CircularClassDefinition,
    /// Verifier detected malformed bytecode (62).
    FailsVerification,
    /// Adding methods is not implemented (63).
    AddMethodNotImplemented,
    /// Schema change is not implemented (64).
    SchemaChangeNotImplemented,
    /// Thread state was modified and is now inconsistent (65).
    InvalidTypestate,
    /// Direct superclass or interface hierarchy changed (66).
    HierarchyChangeNotImplemented,
    /// Deleting a method is not implemented (67).
    DeleteMethodNotImplemented,
    /// Class file version is not supported (68).
    UnsupportedVersion,
    /// Class name in new class file differs from existing class (69).
    NamesDontMatch,
    /// Class modifiers changed (70).
    ClassModifiersChangeNotImplemented,
    /// Method modifiers changed (71).
    MethodModifiersChangeNotImplemented,
    /// Class attribute changed (72).
    ClassAttributeChangeNotImplemented,
    /// Function is not implemented in the VM (99).
    NotImplemented,
    /// Invalid pointer (100).
    NullPointer,
    /// Desired information is not available (101).
    AbsentInformation,
    /// Specified event type ID is not recognized (102).
    InvalidEventType,
    /// Illegal argument (103).
    IllegalArgument,
    /// Out of memory (110).
    OutOfMemory,
    /// Access denied; required capability not enabled (111).
    AccessDenied,
    /// Target VM is no longer running (112).
    VmDead,
    /// Unexpected internal error in target VM (113).
    Internal,
    /// Thread is not attached to the VM (115).
    UnattachedThread,
    /// Object type id or class tag is invalid (500).
    InvalidTag,
    /// Previous invoke has not yet completed (502).
    AlreadyInvoking,
    /// Invalid index (503).
    InvalidIndex,
    /// Invalid length (504).
    InvalidLength,
    /// Invalid string (506).
    InvalidString,
    /// Invalid class loader (507).
    InvalidClassLoader,
    /// Invalid array (508).
    InvalidArray,
    /// Unable to load transport (509).
    TransportLoad,
    /// Unable to initialize transport (510).
    TransportInit,
    /// Native method cannot perform requested operation (511).
    NativeMethod,
    /// Invalid count (512).
    InvalidCount,
    /// Unrecognized numeric error code.
    Unknown(u16),
}

impl ErrorCode {
    /// Returns `true` when this error code is [`ErrorCode::None`].
    #[must_use]
    pub fn is_ok(self) -> bool {
        self == Self::None
    }

    /// Converts a raw big-endian wire error code into [`ErrorCode`].
    #[must_use]
    pub fn from_u16(code: u16) -> Self {
        match code {
            0 => Self::None,
            10 => Self::InvalidThread,
            11 => Self::InvalidThreadGroup,
            12 => Self::InvalidPriority,
            13 => Self::ThreadNotSuspended,
            14 => Self::ThreadSuspended,
            15 => Self::ThreadNotAlive,
            20 => Self::InvalidObject,
            21 => Self::InvalidClass,
            22 => Self::ClassNotPrepared,
            23 => Self::InvalidMethodId,
            24 => Self::InvalidLocation,
            25 => Self::InvalidFieldId,
            30 => Self::InvalidFrameId,
            31 => Self::NoMoreFrames,
            32 => Self::OpaqueFrame,
            33 => Self::NotCurrentFrame,
            34 => Self::TypeMismatch,
            35 => Self::InvalidSlot,
            40 => Self::Duplicate,
            41 => Self::NotFound,
            50 => Self::InvalidMonitor,
            51 => Self::NotMonitorOwner,
            52 => Self::Interrupt,
            60 => Self::InvalidClassFormat,
            61 => Self::CircularClassDefinition,
            62 => Self::FailsVerification,
            63 => Self::AddMethodNotImplemented,
            64 => Self::SchemaChangeNotImplemented,
            65 => Self::InvalidTypestate,
            66 => Self::HierarchyChangeNotImplemented,
            67 => Self::DeleteMethodNotImplemented,
            68 => Self::UnsupportedVersion,
            69 => Self::NamesDontMatch,
            70 => Self::ClassModifiersChangeNotImplemented,
            71 => Self::MethodModifiersChangeNotImplemented,
            72 => Self::ClassAttributeChangeNotImplemented,
            99 => Self::NotImplemented,
            100 => Self::NullPointer,
            101 => Self::AbsentInformation,
            102 => Self::InvalidEventType,
            103 => Self::IllegalArgument,
            110 => Self::OutOfMemory,
            111 => Self::AccessDenied,
            112 => Self::VmDead,
            113 => Self::Internal,
            115 => Self::UnattachedThread,
            500 => Self::InvalidTag,
            502 => Self::AlreadyInvoking,
            503 => Self::InvalidIndex,
            504 => Self::InvalidLength,
            506 => Self::InvalidString,
            507 => Self::InvalidClassLoader,
            508 => Self::InvalidArray,
            509 => Self::TransportLoad,
            510 => Self::TransportInit,
            511 => Self::NativeMethod,
            512 => Self::InvalidCount,
            other => Self::Unknown(other),
        }
    }

    /// Returns the numeric wire error code.
    #[must_use]
    pub fn as_u16(self) -> u16 {
        match self {
            Self::None => 0,
            Self::InvalidThread => 10,
            Self::InvalidThreadGroup => 11,
            Self::InvalidPriority => 12,
            Self::ThreadNotSuspended => 13,
            Self::ThreadSuspended => 14,
            Self::ThreadNotAlive => 15,
            Self::InvalidObject => 20,
            Self::InvalidClass => 21,
            Self::ClassNotPrepared => 22,
            Self::InvalidMethodId => 23,
            Self::InvalidLocation => 24,
            Self::InvalidFieldId => 25,
            Self::InvalidFrameId => 30,
            Self::NoMoreFrames => 31,
            Self::OpaqueFrame => 32,
            Self::NotCurrentFrame => 33,
            Self::TypeMismatch => 34,
            Self::InvalidSlot => 35,
            Self::Duplicate => 40,
            Self::NotFound => 41,
            Self::InvalidMonitor => 50,
            Self::NotMonitorOwner => 51,
            Self::Interrupt => 52,
            Self::InvalidClassFormat => 60,
            Self::CircularClassDefinition => 61,
            Self::FailsVerification => 62,
            Self::AddMethodNotImplemented => 63,
            Self::SchemaChangeNotImplemented => 64,
            Self::InvalidTypestate => 65,
            Self::HierarchyChangeNotImplemented => 66,
            Self::DeleteMethodNotImplemented => 67,
            Self::UnsupportedVersion => 68,
            Self::NamesDontMatch => 69,
            Self::ClassModifiersChangeNotImplemented => 70,
            Self::MethodModifiersChangeNotImplemented => 71,
            Self::ClassAttributeChangeNotImplemented => 72,
            Self::NotImplemented => 99,
            Self::NullPointer => 100,
            Self::AbsentInformation => 101,
            Self::InvalidEventType => 102,
            Self::IllegalArgument => 103,
            Self::OutOfMemory => 110,
            Self::AccessDenied => 111,
            Self::VmDead => 112,
            Self::Internal => 113,
            Self::UnattachedThread => 115,
            Self::InvalidTag => 500,
            Self::AlreadyInvoking => 502,
            Self::InvalidIndex => 503,
            Self::InvalidLength => 504,
            Self::InvalidString => 506,
            Self::InvalidClassLoader => 507,
            Self::InvalidArray => 508,
            Self::TransportLoad => 509,
            Self::TransportInit => 510,
            Self::NativeMethod => 511,
            Self::InvalidCount => 512,
            Self::Unknown(code) => code,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::None => "NONE",
            Self::InvalidThread => "INVALID_THREAD",
            Self::InvalidThreadGroup => "INVALID_THREAD_GROUP",
            Self::InvalidPriority => "INVALID_PRIORITY",
            Self::ThreadNotSuspended => "THREAD_NOT_SUSPENDED",
            Self::ThreadSuspended => "THREAD_SUSPENDED",
            Self::ThreadNotAlive => "THREAD_NOT_ALIVE",
            Self::InvalidObject => "INVALID_OBJECT",
            Self::InvalidClass => "INVALID_CLASS",
            Self::ClassNotPrepared => "CLASS_NOT_PREPARED",
            Self::InvalidMethodId => "INVALID_METHODID",
            Self::InvalidLocation => "INVALID_LOCATION",
            Self::InvalidFieldId => "INVALID_FIELDID",
            Self::InvalidFrameId => "INVALID_FRAMEID",
            Self::NoMoreFrames => "NO_MORE_FRAMES",
            Self::OpaqueFrame => "OPAQUE_FRAME",
            Self::NotCurrentFrame => "NOT_CURRENT_FRAME",
            Self::TypeMismatch => "TYPE_MISMATCH",
            Self::InvalidSlot => "INVALID_SLOT",
            Self::Duplicate => "DUPLICATE",
            Self::NotFound => "NOT_FOUND",
            Self::InvalidMonitor => "INVALID_MONITOR",
            Self::NotMonitorOwner => "NOT_MONITOR_OWNER",
            Self::Interrupt => "INTERRUPT",
            Self::InvalidClassFormat => "INVALID_CLASS_FORMAT",
            Self::CircularClassDefinition => "CIRCULAR_CLASS_DEFINITION",
            Self::FailsVerification => "FAILS_VERIFICATION",
            Self::AddMethodNotImplemented => "ADD_METHOD_NOT_IMPLEMENTED",
            Self::SchemaChangeNotImplemented => "SCHEMA_CHANGE_NOT_IMPLEMENTED",
            Self::InvalidTypestate => "INVALID_TYPESTATE",
            Self::HierarchyChangeNotImplemented => "HIERARCHY_CHANGE_NOT_IMPLEMENTED",
            Self::DeleteMethodNotImplemented => "DELETE_METHOD_NOT_IMPLEMENTED",
            Self::UnsupportedVersion => "UNSUPPORTED_VERSION",
            Self::NamesDontMatch => "NAMES_DONT_MATCH",
            Self::ClassModifiersChangeNotImplemented => "CLASS_MODIFIERS_CHANGE_NOT_IMPLEMENTED",
            Self::MethodModifiersChangeNotImplemented => "METHOD_MODIFIERS_CHANGE_NOT_IMPLEMENTED",
            Self::ClassAttributeChangeNotImplemented => "CLASS_ATTRIBUTE_CHANGE_NOT_IMPLEMENTED",
            Self::NotImplemented => "NOT_IMPLEMENTED",
            Self::NullPointer => "NULL_POINTER",
            Self::AbsentInformation => "ABSENT_INFORMATION",
            Self::InvalidEventType => "INVALID_EVENT_TYPE",
            Self::IllegalArgument => "ILLEGAL_ARGUMENT",
            Self::OutOfMemory => "OUT_OF_MEMORY",
            Self::AccessDenied => "ACCESS_DENIED",
            Self::VmDead => "VM_DEAD",
            Self::Internal => "INTERNAL",
            Self::UnattachedThread => "UNATTACHED_THREAD",
            Self::InvalidTag => "INVALID_TAG",
            Self::AlreadyInvoking => "ALREADY_INVOKING",
            Self::InvalidIndex => "INVALID_INDEX",
            Self::InvalidLength => "INVALID_LENGTH",
            Self::InvalidString => "INVALID_STRING",
            Self::InvalidClassLoader => "INVALID_CLASS_LOADER",
            Self::InvalidArray => "INVALID_ARRAY",
            Self::TransportLoad => "TRANSPORT_LOAD",
            Self::TransportInit => "TRANSPORT_INIT",
            Self::NativeMethod => "NATIVE_METHOD",
            Self::InvalidCount => "INVALID_COUNT",
            Self::Unknown(code) => return write!(f, "UNKNOWN({code})"),
        };
        write!(f, "{name} ({})", self.as_u16())
    }
}

/// JDWP value type tag byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Tag {
    /// Array object (`'['`, 91).
    Array = b'[',
    /// Signed 8-bit byte (`'B'`, 66).
    Byte = b'B',
    /// 16-bit UTF-16 character (`'C'`, 67).
    Char = b'C',
    /// Object reference (`'L'`, 76).
    Object = b'L',
    /// 32-bit IEEE 754 float (`'F'`, 70).
    Float = b'F',
    /// 64-bit IEEE 754 double (`'D'`, 68).
    Double = b'D',
    /// Signed 32-bit integer (`'I'`, 73).
    Int = b'I',
    /// Signed 64-bit integer (`'J'`, 74).
    Long = b'J',
    /// Signed 16-bit integer (`'S'`, 83).
    Short = b'S',
    /// Void (`'V'`, 86).
    Void = b'V',
    /// Boolean (`'Z'`, 90).
    Boolean = b'Z',
    /// `java.lang.String` reference (`'s'`, 115).
    String = b's',
    /// `java.lang.Thread` reference (`'t'`, 116).
    Thread = b't',
    /// `java.lang.ThreadGroup` reference (`'g'`, 103).
    ThreadGroup = b'g',
    /// `java.lang.ClassLoader` reference (`'l'`, 108).
    ClassLoader = b'l',
    /// `java.lang.Class` reference (`'c'`, 99).
    ClassObject = b'c',
}

impl Tag {
    /// Returns the numeric tag byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire tag byte into a [`Tag`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `byte` is not a valid JDWP tag.
    pub fn from_u8(byte: u8) -> Result<Self> {
        match byte {
            b'[' => Ok(Self::Array),
            b'B' => Ok(Self::Byte),
            b'C' => Ok(Self::Char),
            b'L' => Ok(Self::Object),
            b'F' => Ok(Self::Float),
            b'D' => Ok(Self::Double),
            b'I' => Ok(Self::Int),
            b'J' => Ok(Self::Long),
            b'S' => Ok(Self::Short),
            b'V' => Ok(Self::Void),
            b'Z' => Ok(Self::Boolean),
            b's' => Ok(Self::String),
            b't' => Ok(Self::Thread),
            b'g' => Ok(Self::ThreadGroup),
            b'l' => Ok(Self::ClassLoader),
            b'c' => Ok(Self::ClassObject),
            other => Err(Error::Protocol(format!(
                "unknown JDWP tag byte: {other:#04x}"
            ))),
        }
    }

    /// Derives the JDWP [`Tag`] corresponding to a JNI field or variable signature.
    #[must_use]
    pub fn from_signature(signature: &str) -> Option<Self> {
        let first = signature.as_bytes().first().copied()?;
        match first {
            b'B' => Some(Self::Byte),
            b'C' => Some(Self::Char),
            b'D' => Some(Self::Double),
            b'F' => Some(Self::Float),
            b'I' => Some(Self::Int),
            b'J' => Some(Self::Long),
            b'S' => Some(Self::Short),
            b'Z' => Some(Self::Boolean),
            b'V' => Some(Self::Void),
            b'[' => Some(Self::Array),
            b'L' => Some(Self::Object),
            _ => None,
        }
    }

    /// Returns `true` if this tag represents an object/reference type (including arrays and
    /// specialized object tags like `String` or `Thread`).
    #[must_use]
    pub fn is_reference(self) -> bool {
        matches!(
            self,
            Self::Array
                | Self::Object
                | Self::String
                | Self::Thread
                | Self::ThreadGroup
                | Self::ClassLoader
                | Self::ClassObject
        )
    }

    /// Returns `true` if this tag represents a Java primitive type.
    #[must_use]
    pub fn is_primitive(self) -> bool {
        matches!(
            self,
            Self::Byte
                | Self::Char
                | Self::Float
                | Self::Double
                | Self::Int
                | Self::Long
                | Self::Short
                | Self::Boolean
        )
    }
}

/// JDWP reference type classification (`TypeTag`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TypeTag {
    /// Class reference type (1).
    Class = 1,
    /// Interface reference type (2).
    Interface = 2,
    /// Array reference type (3).
    Array = 3,
}

impl TypeTag {
    /// Returns the numeric wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire byte into a [`TypeTag`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `byte` is not 1, 2, or 3.
    pub fn from_u8(byte: u8) -> Result<Self> {
        match byte {
            1 => Ok(Self::Class),
            2 => Ok(Self::Interface),
            3 => Ok(Self::Array),
            other => Err(Error::Protocol(format!("unknown JDWP TypeTag: {other}"))),
        }
    }
}

/// JDWP event kind identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EventKind {
    /// Single step completion (1).
    SingleStep = 1,
    /// Breakpoint hit (2).
    Breakpoint = 2,
    /// Frame pop (3).
    FramePop = 3,
    /// Exception thrown (4).
    Exception = 4,
    /// User-defined event (5).
    UserDefined = 5,
    /// Thread start (6).
    ThreadStart = 6,
    /// Thread death (7).
    ThreadDeath = 7,
    /// Class prepare (8).
    ClassPrepare = 8,
    /// Class unload (9).
    ClassUnload = 9,
    /// Class load (10).
    ClassLoad = 10,
    /// Field access watchpoint (20).
    FieldAccess = 20,
    /// Field modification watchpoint (21).
    FieldModification = 21,
    /// Exception catch (30).
    ExceptionCatch = 30,
    /// Method entry (40).
    MethodEntry = 40,
    /// Method exit (41).
    MethodExit = 41,
    /// Method exit with return value (42).
    MethodExitWithReturnValue = 42,
    /// Monitor contended enter (43).
    MonitorContendedEnter = 43,
    /// Monitor contended entered (44).
    MonitorContendedEntered = 44,
    /// Monitor wait (45).
    MonitorWait = 45,
    /// Monitor waited (46).
    MonitorWaited = 46,
    /// Virtual machine start (90).
    VmStart = 90,
    /// Virtual machine death (99).
    VmDeath = 99,
    /// Virtual machine disconnected (100).
    VmDisconnected = 100,
}

impl EventKind {
    /// Returns the numeric wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire byte into an [`EventKind`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `byte` is not a recognized JDWP event kind.
    pub fn from_u8(byte: u8) -> Result<Self> {
        match byte {
            1 => Ok(Self::SingleStep),
            2 => Ok(Self::Breakpoint),
            3 => Ok(Self::FramePop),
            4 => Ok(Self::Exception),
            5 => Ok(Self::UserDefined),
            6 => Ok(Self::ThreadStart),
            7 => Ok(Self::ThreadDeath),
            8 => Ok(Self::ClassPrepare),
            9 => Ok(Self::ClassUnload),
            10 => Ok(Self::ClassLoad),
            20 => Ok(Self::FieldAccess),
            21 => Ok(Self::FieldModification),
            30 => Ok(Self::ExceptionCatch),
            40 => Ok(Self::MethodEntry),
            41 => Ok(Self::MethodExit),
            42 => Ok(Self::MethodExitWithReturnValue),
            43 => Ok(Self::MonitorContendedEnter),
            44 => Ok(Self::MonitorContendedEntered),
            45 => Ok(Self::MonitorWait),
            46 => Ok(Self::MonitorWaited),
            90 => Ok(Self::VmStart),
            99 => Ok(Self::VmDeath),
            100 => Ok(Self::VmDisconnected),
            other => Err(Error::Protocol(format!("unknown JDWP EventKind: {other}"))),
        }
    }
}

/// JDWP thread suspension policy for event requests and composite events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SuspendPolicy {
    /// Suspend no threads when the event occurs (0).
    None = 0,
    /// Suspend only the thread that generated the event (1).
    EventThread = 1,
    /// Suspend all threads in the VM (2).
    All = 2,
}

impl SuspendPolicy {
    /// Returns the numeric wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire byte into a [`SuspendPolicy`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `byte` is not 0, 1, or 2.
    pub fn from_u8(byte: u8) -> Result<Self> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::EventThread),
            2 => Ok(Self::All),
            other => Err(Error::Protocol(format!(
                "unknown JDWP SuspendPolicy: {other}"
            ))),
        }
    }
}

/// JDWP single-step granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum StepSize {
    /// Step by the smallest possible increment (single bytecode instruction, 0).
    Min = 0,
    /// Step to the next source line if line table information is available (1).
    Line = 1,
}

impl StepSize {
    /// Returns the wire `i32` representation.
    #[must_use]
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// JDWP single-step call depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum StepDepth {
    /// Step into method calls (0).
    Into = 0,
    /// Step over method calls (1).
    Over = 1,
    /// Step out of the current method frame (2).
    Out = 2,
}

impl StepDepth {
    /// Returns the wire `i32` representation.
    #[must_use]
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// Bitmask options passed to JDWP `InvokeMethod` and `NewInstance` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct InvokeOptions(pub u32);

impl InvokeOptions {
    /// No special invocation options (resume all threads during invoke).
    pub const NONE: Self = Self(0);
    /// Resume only the target thread during invocation (`0x01`).
    pub const SINGLE_THREADED: Self = Self(0x01);
    /// Perform non-virtual method dispatch (`0x02`).
    pub const NONVIRTUAL: Self = Self(0x02);

    /// Combines two [`InvokeOptions`] bitmasks.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the underlying bitmask.
    #[must_use]
    pub fn bits(self) -> u32 {
        self.0
    }
}

/// Class lifecycle status flags reported by JDWP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct ClassStatus(pub u32);

impl ClassStatus {
    /// Class has been verified (`1`).
    pub const VERIFIED: u32 = 1;
    /// Class has been prepared (`2`).
    pub const PREPARED: u32 = 2;
    /// Class has been initialized (`4`).
    pub const INITIALIZED: u32 = 4;
    /// Class initialization failed (`8`).
    pub const ERROR: u32 = 8;

    /// Returns `true` if the `VERIFIED` bit is set.
    #[must_use]
    pub fn is_verified(self) -> bool {
        (self.0 & Self::VERIFIED) != 0
    }

    /// Returns `true` if the `PREPARED` bit is set.
    #[must_use]
    pub fn is_prepared(self) -> bool {
        (self.0 & Self::PREPARED) != 0
    }

    /// Returns `true` if the `INITIALIZED` bit is set.
    #[must_use]
    pub fn is_initialized(self) -> bool {
        (self.0 & Self::INITIALIZED) != 0
    }

    /// Returns `true` if the `ERROR` bit is set.
    #[must_use]
    pub fn is_error(self) -> bool {
        (self.0 & Self::ERROR) != 0
    }
}

/// Thread execution status returned by `ThreadReference.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ThreadStatus {
    /// Thread has terminated (0).
    Zombie = 0,
    /// Thread is runnable or running (1).
    Running = 1,
    /// Thread is sleeping (2).
    Sleeping = 2,
    /// Thread is blocked waiting to enter a monitor (3).
    Monitor = 3,
    /// Thread is waiting in `Object.wait` or park (4).
    Wait = 4,
}

impl ThreadStatus {
    /// Returns the numeric wire value.
    #[must_use]
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    /// Parses a wire `i32` into a [`ThreadStatus`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `value` is not in `0..=4`.
    pub fn from_i32(value: i32) -> Result<Self> {
        match value {
            0 => Ok(Self::Zombie),
            1 => Ok(Self::Running),
            2 => Ok(Self::Sleeping),
            3 => Ok(Self::Monitor),
            4 => Ok(Self::Wait),
            other => Err(Error::Protocol(format!(
                "unknown JDWP ThreadStatus: {other}"
            ))),
        }
    }
}

impl fmt::Display for ThreadStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Zombie => "zombie",
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Monitor => "cond. waiting",
            Self::Wait => "waiting in a monitor",
        };
        f.write_str(label)
    }
}
