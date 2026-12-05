//! Java Debug Wire Protocol (JDWP) binary codec, constants, and JNI signature utilities.
//!
//! This module is target-independent and compiles cleanly on native platforms as well as
//! `wasm32-wasip2`.

use crate::error::{Error, Result};
use std::fmt;

/// The 14-byte JDWP connection handshake banner exchanged immediately upon transport connect.
pub const JDWP_HANDSHAKE: &[u8; 14] = b"JDWP-Handshake";

/// Byte length of every JDWP packet header.
pub const HEADER_LEN: usize = 11;

/// Packet flag bit indicating a reply packet (`0x80`).
pub const REPLY_FLAG: u8 = 0x80;

/// Thread suspend status bit returned by `ThreadReference.Status` when a thread is suspended.
pub const SUSPEND_STATUS_SUSPENDED: u32 = 1;

/// Maximum allowed JDWP packet size (64 MiB) to protect against corrupt length prefixes.
pub const MAX_PACKET_LEN: usize = 64 * 1024 * 1024;

/// A framed JDWP command or reply packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// Outbound or inbound command packet.
    Command(CommandPacket),
    /// Reply packet correlated to an earlier command packet by `id`.
    Reply(ReplyPacket),
}

impl Packet {
    /// Returns the packet correlation identifier.
    #[must_use]
    pub fn id(&self) -> u32 {
        match self {
            Self::Command(cmd) => cmd.id,
            Self::Reply(reply) => reply.id,
        }
    }

    /// Encodes the packet (11-byte header + payload) into big-endian wire bytes.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if the encoded packet length exceeds `u32::MAX` or
    /// [`MAX_PACKET_LEN`].
    pub fn encode(&self) -> Result<Vec<u8>> {
        let data_len = match self {
            Self::Command(cmd) => cmd.data.len(),
            Self::Reply(reply) => reply.data.len(),
        };
        let total_len = HEADER_LEN
            .checked_add(data_len)
            .ok_or_else(|| Error::Protocol("JDWP packet length overflow".to_string()))?;
        if total_len > MAX_PACKET_LEN {
            return Err(Error::Protocol(format!(
                "JDWP packet length {total_len} exceeds maximum {MAX_PACKET_LEN}"
            )));
        }
        let length_u32 = u32::try_from(total_len)
            .map_err(|_| Error::Protocol("JDWP packet length exceeds u32::MAX".to_string()))?;

        let mut buf = Vec::with_capacity(total_len);
        buf.extend_from_slice(&length_u32.to_be_bytes());
        match self {
            Self::Command(cmd) => {
                buf.extend_from_slice(&cmd.id.to_be_bytes());
                buf.push(cmd.flags & !REPLY_FLAG);
                buf.push(cmd.command_set);
                buf.push(cmd.command);
                buf.extend_from_slice(&cmd.data);
            }
            Self::Reply(reply) => {
                buf.extend_from_slice(&reply.id.to_be_bytes());
                buf.push(reply.flags | REPLY_FLAG);
                buf.extend_from_slice(&reply.error_code.as_u16().to_be_bytes());
                buf.extend_from_slice(&reply.data);
            }
        }
        Ok(buf)
    }

    /// Decodes a complete JDWP packet from its raw wire bytes.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `bytes` is shorter than 11 bytes or its declared length does
    /// not match `bytes.len()`.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let header = bytes
            .get(..HEADER_LEN)
            .ok_or_else(|| Error::Protocol("truncated JDWP packet header".to_string()))?;
        let length = u32::from_be_bytes([
            *header
                .first()
                .ok_or_else(|| Error::Protocol("missing length byte".to_string()))?,
            *header
                .get(1)
                .ok_or_else(|| Error::Protocol("missing length byte".to_string()))?,
            *header
                .get(2)
                .ok_or_else(|| Error::Protocol("missing length byte".to_string()))?,
            *header
                .get(3)
                .ok_or_else(|| Error::Protocol("missing length byte".to_string()))?,
        ]);
        let declared_len = usize::try_from(length)
            .map_err(|_| Error::Protocol("JDWP packet length exceeds usize".to_string()))?;
        if declared_len < HEADER_LEN {
            return Err(Error::Protocol(format!(
                "invalid JDWP packet length {declared_len} < {HEADER_LEN}"
            )));
        }
        if declared_len != bytes.len() {
            return Err(Error::Protocol(format!(
                "JDWP packet length mismatch: header declares {declared_len}, got {}",
                bytes.len()
            )));
        }
        let id = u32::from_be_bytes([
            *header
                .get(4)
                .ok_or_else(|| Error::Protocol("missing id byte".to_string()))?,
            *header
                .get(5)
                .ok_or_else(|| Error::Protocol("missing id byte".to_string()))?,
            *header
                .get(6)
                .ok_or_else(|| Error::Protocol("missing id byte".to_string()))?,
            *header
                .get(7)
                .ok_or_else(|| Error::Protocol("missing id byte".to_string()))?,
        ]);
        let flags = *header
            .get(8)
            .ok_or_else(|| Error::Protocol("missing flags byte".to_string()))?;
        let b9 = *header
            .get(9)
            .ok_or_else(|| Error::Protocol("missing header byte 9".to_string()))?;
        let b10 = *header
            .get(10)
            .ok_or_else(|| Error::Protocol("missing header byte 10".to_string()))?;
        let data = bytes
            .get(HEADER_LEN..)
            .ok_or_else(|| Error::Protocol("missing JDWP packet payload".to_string()))?
            .to_vec();

        if (flags & REPLY_FLAG) != 0 {
            let error_code = ErrorCode::from_u16(u16::from_be_bytes([b9, b10]));
            Ok(Self::Reply(ReplyPacket {
                id,
                flags,
                error_code,
                data,
            }))
        } else {
            Ok(Self::Command(CommandPacket {
                id,
                flags,
                command_set: b9,
                command: b10,
                data,
            }))
        }
    }
}

/// A JDWP command packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPacket {
    /// Unique packet identifier.
    pub id: u32,
    /// Packet flags (bit 7 is cleared for command packets).
    pub flags: u8,
    /// JDWP command set identifier.
    pub command_set: u8,
    /// Command identifier within `command_set`.
    pub command: u8,
    /// Big-endian command payload bytes.
    pub data: Vec<u8>,
}

impl CommandPacket {
    /// Creates a new command packet with default `flags = 0`.
    #[must_use]
    pub fn new(id: u32, command_set: CommandSet, command: u8, data: Vec<u8>) -> Self {
        Self {
            id,
            flags: 0,
            command_set: command_set.as_u8(),
            command,
            data,
        }
    }
}

/// A JDWP reply packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyPacket {
    /// Matching command packet identifier.
    pub id: u32,
    /// Packet flags (bit 7 is set for reply packets).
    pub flags: u8,
    /// JDWP error code (`ErrorCode::None` on success).
    pub error_code: ErrorCode,
    /// Big-endian reply payload bytes.
    pub data: Vec<u8>,
}

impl ReplyPacket {
    /// Creates a successful reply packet with `ErrorCode::None`.
    #[must_use]
    pub fn ok(id: u32, data: Vec<u8>) -> Self {
        Self {
            id,
            flags: REPLY_FLAG,
            error_code: ErrorCode::None,
            data,
        }
    }

    /// Creates an error reply packet with an empty payload.
    #[must_use]
    pub fn err(id: u32, error_code: ErrorCode) -> Self {
        Self {
            id,
            flags: REPLY_FLAG,
            error_code,
            data: Vec::new(),
        }
    }
}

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

/// Variable-width identifier sizes negotiated via `VirtualMachine.IDSizes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdSizes {
    /// Width of `fieldID` in bytes (typically 4 or 8).
    pub field_id_size: u8,
    /// Width of `methodID` in bytes (typically 4 or 8).
    pub method_id_size: u8,
    /// Width of `objectID`, `threadID`, `stringID`, `moduleID`, etc. in bytes.
    pub object_id_size: u8,
    /// Width of `referenceTypeID`, `classID`, `interfaceID`, `arrayTypeID` in bytes.
    pub reference_type_id_size: u8,
    /// Width of `frameID` in bytes.
    pub frame_id_size: u8,
}

impl Default for IdSizes {
    fn default() -> Self {
        Self {
            field_id_size: 8,
            method_id_size: 8,
            object_id_size: 8,
            reference_type_id_size: 8,
            frame_id_size: 8,
        }
    }
}

/// A JDWP bytecode location within a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Location {
    /// Reference type kind (class, interface, or array).
    pub type_tag: TypeTag,
    /// Declaring reference type ID.
    pub class_id: u64,
    /// Method ID within `class_id`.
    pub method_id: u64,
    /// Bytecode offset (always encoded as 8 bytes in JDWP).
    pub index: u64,
}

/// A JDWP `tagged-objectID` (1-byte [`Tag`] + variable-width `objectID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaggedObjectId {
    /// Object reference tag.
    pub tag: Tag,
    /// Object ID (`0` represents `null`).
    pub object_id: u64,
}

impl TaggedObjectId {
    /// Returns `true` when `object_id == 0`.
    #[must_use]
    pub fn is_null(self) -> bool {
        self.object_id == 0
    }
}

/// A tagged JDWP runtime value (`tag` + typed payload).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaggedValue {
    /// Array reference ID.
    Array(u64),
    /// Signed 8-bit `byte`.
    Byte(i8),
    /// 16-bit `char` UTF-16 code unit.
    Char(u16),
    /// Object reference ID (`0` denotes `null`).
    Object(u64),
    /// 32-bit `float`.
    Float(f32),
    /// 64-bit `double`.
    Double(f64),
    /// Signed 32-bit `int`.
    Int(i32),
    /// Signed 64-bit `long`.
    Long(i64),
    /// Signed 16-bit `short`.
    Short(i16),
    /// `void` return value.
    Void,
    /// `boolean` value.
    Boolean(bool),
    /// `java.lang.String` reference ID.
    String(u64),
    /// `java.lang.Thread` reference ID.
    Thread(u64),
    /// `java.lang.ThreadGroup` reference ID.
    ThreadGroup(u64),
    /// `java.lang.ClassLoader` reference ID.
    ClassLoader(u64),
    /// `java.lang.Class` reference ID.
    ClassObject(u64),
}

impl TaggedValue {
    /// Returns the JDWP [`Tag`] for this value.
    #[must_use]
    pub fn tag(&self) -> Tag {
        match self {
            Self::Array(_) => Tag::Array,
            Self::Byte(_) => Tag::Byte,
            Self::Char(_) => Tag::Char,
            Self::Object(_) => Tag::Object,
            Self::Float(_) => Tag::Float,
            Self::Double(_) => Tag::Double,
            Self::Int(_) => Tag::Int,
            Self::Long(_) => Tag::Long,
            Self::Short(_) => Tag::Short,
            Self::Void => Tag::Void,
            Self::Boolean(_) => Tag::Boolean,
            Self::String(_) => Tag::String,
            Self::Thread(_) => Tag::Thread,
            Self::ThreadGroup(_) => Tag::ThreadGroup,
            Self::ClassLoader(_) => Tag::ClassLoader,
            Self::ClassObject(_) => Tag::ClassObject,
        }
    }

    /// Strips the tag byte, producing an [`UntaggedValue`].
    #[must_use]
    pub fn to_untagged(&self) -> UntaggedValue {
        match *self {
            Self::Array(id)
            | Self::Object(id)
            | Self::String(id)
            | Self::Thread(id)
            | Self::ThreadGroup(id)
            | Self::ClassLoader(id)
            | Self::ClassObject(id) => UntaggedValue::Object(id),
            Self::Byte(v) => UntaggedValue::Byte(v),
            Self::Char(v) => UntaggedValue::Char(v),
            Self::Float(v) => UntaggedValue::Float(v),
            Self::Double(v) => UntaggedValue::Double(v),
            Self::Int(v) => UntaggedValue::Int(v),
            Self::Long(v) => UntaggedValue::Long(v),
            Self::Short(v) => UntaggedValue::Short(v),
            Self::Void => UntaggedValue::Void,
            Self::Boolean(v) => UntaggedValue::Boolean(v),
        }
    }

    /// Returns the underlying object ID if this value is any reference type.
    #[must_use]
    pub fn as_object_id(&self) -> Option<u64> {
        match *self {
            Self::Array(id)
            | Self::Object(id)
            | Self::String(id)
            | Self::Thread(id)
            | Self::ThreadGroup(id)
            | Self::ClassLoader(id)
            | Self::ClassObject(id) => Some(id),
            _ => None,
        }
    }

    /// Returns `true` if this value is a null object reference (`id == 0`).
    #[must_use]
    pub fn is_null(&self) -> bool {
        self.as_object_id() == Some(0)
    }
}

/// An untagged JDWP value payload (used by `SetValues` commands and primitive array regions).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UntaggedValue {
    /// Object, array, string, thread, thread group, class loader, or class object ID.
    Object(u64),
    /// Signed 8-bit `byte`.
    Byte(i8),
    /// 16-bit `char`.
    Char(u16),
    /// 32-bit `float`.
    Float(f32),
    /// 64-bit `double`.
    Double(f64),
    /// Signed 32-bit `int`.
    Int(i32),
    /// Signed 64-bit `long`.
    Long(i64),
    /// Signed 16-bit `short`.
    Short(i16),
    /// Empty `void` payload.
    Void,
    /// `boolean` value.
    Boolean(bool),
}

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

/// Big-endian JDWP payload decoder parameterized by [`IdSizes`].
#[derive(Debug, Clone)]
pub struct PacketReader<'a> {
    data: &'a [u8],
    pos: usize,
    id_sizes: IdSizes,
}

impl<'a> PacketReader<'a> {
    /// Creates a new reader over `data` using `id_sizes` for variable-width IDs.
    #[must_use]
    pub fn new(data: &'a [u8], id_sizes: IdSizes) -> Self {
        Self {
            data,
            pos: 0,
            id_sizes,
        }
    }

    /// Returns the number of unread bytes remaining in the buffer.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Returns the active [`IdSizes`].
    #[must_use]
    pub fn id_sizes(&self) -> IdSizes {
        self.id_sizes
    }

    /// Reads an exact slice of `len` bytes.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if fewer than `len` bytes remain.
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| Error::Protocol("packet read offset overflow".to_string()))?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            Error::Protocol(format!(
                "unexpected EOF in JDWP payload: needed {len} bytes, {} remaining",
                self.remaining()
            ))
        })?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads a single unsigned byte.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_u8(&mut self) -> Result<u8> {
        let slice = self.read_bytes(1)?;
        slice
            .first()
            .copied()
            .ok_or_else(|| Error::Protocol("unexpected EOF reading u8".to_string()))
    }

    /// Reads a single signed byte.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_i8(&mut self) -> Result<i8> {
        Ok(i8::from_be_bytes([self.read_u8()?]))
    }

    /// Reads a JDWP boolean byte (`0` = `false`, non-zero = `true`).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    /// Reads a big-endian `u16`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_u16(&mut self) -> Result<u16> {
        let b = self.read_bytes(2)?;
        let arr: [u8; 2] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated u16".to_string()))?;
        Ok(u16::from_be_bytes(arr))
    }

    /// Reads a big-endian `i16`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_i16(&mut self) -> Result<i16> {
        let b = self.read_bytes(2)?;
        let arr: [u8; 2] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated i16".to_string()))?;
        Ok(i16::from_be_bytes(arr))
    }

    /// Reads a big-endian `u32`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_u32(&mut self) -> Result<u32> {
        let b = self.read_bytes(4)?;
        let arr: [u8; 4] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated u32".to_string()))?;
        Ok(u32::from_be_bytes(arr))
    }

    /// Reads a big-endian `i32`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_i32(&mut self) -> Result<i32> {
        let b = self.read_bytes(4)?;
        let arr: [u8; 4] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated i32".to_string()))?;
        Ok(i32::from_be_bytes(arr))
    }

    /// Reads a big-endian `u64`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_u64(&mut self) -> Result<u64> {
        let b = self.read_bytes(8)?;
        let arr: [u8; 8] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated u64".to_string()))?;
        Ok(u64::from_be_bytes(arr))
    }

    /// Reads a big-endian `i64`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_i64(&mut self) -> Result<i64> {
        let b = self.read_bytes(8)?;
        let arr: [u8; 8] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated i64".to_string()))?;
        Ok(i64::from_be_bytes(arr))
    }

    /// Reads a big-endian IEEE 754 `f32`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_f32(&mut self) -> Result<f32> {
        let b = self.read_bytes(4)?;
        let arr: [u8; 4] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated f32".to_string()))?;
        Ok(f32::from_be_bytes(arr))
    }

    /// Reads a big-endian IEEE 754 `f64`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF.
    pub fn read_f64(&mut self) -> Result<f64> {
        let b = self.read_bytes(8)?;
        let arr: [u8; 8] = b
            .try_into()
            .map_err(|_| Error::Protocol("truncated f64".to_string()))?;
        Ok(f64::from_be_bytes(arr))
    }

    /// Reads a length-prefixed UTF-8 JDWP string.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on unexpected EOF or invalid UTF-8.
    pub fn read_string(&mut self) -> Result<String> {
        let len = usize::try_from(self.read_u32()?)
            .map_err(|_| Error::Protocol("JDWP string length exceeds usize".to_string()))?;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|err| Error::Protocol(format!("invalid UTF-8 in JDWP string: {err}")))
    }

    /// Reads a non-negative `i32` count and converts it to `usize`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if the count is negative or exceeds `usize`.
    pub fn read_count(&mut self) -> Result<usize> {
        let raw = self.read_i32()?;
        usize::try_from(raw).map_err(|_| Error::Protocol(format!("negative JDWP count: {raw}")))
    }

    /// Reads a variable-width big-endian JDWP ID of `width` bytes (`1..=8`).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `width` is `0` or `> 8`, or on unexpected EOF.
    pub fn read_id(&mut self, width: u8) -> Result<u64> {
        if width == 0 || width > 8 {
            return Err(Error::Protocol(format!("invalid JDWP ID width: {width}")));
        }
        let bytes = self.read_bytes(usize::from(width))?;
        let mut value = 0u64;
        for &byte in bytes {
            value = (value << 8) | u64::from(byte);
        }
        Ok(value)
    }

    /// Reads a `fieldID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid width or EOF.
    pub fn read_field_id(&mut self) -> Result<u64> {
        self.read_id(self.id_sizes.field_id_size)
    }

    /// Reads a `methodID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid width or EOF.
    pub fn read_method_id(&mut self) -> Result<u64> {
        self.read_id(self.id_sizes.method_id_size)
    }

    /// Reads an `objectID` (also used for threads, thread groups, strings, arrays, class loaders,
    /// class objects, and modules).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid width or EOF.
    pub fn read_object_id(&mut self) -> Result<u64> {
        self.read_id(self.id_sizes.object_id_size)
    }

    /// Reads a `referenceTypeID` (also used for classes, interfaces, and array types).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid width or EOF.
    pub fn read_reference_type_id(&mut self) -> Result<u64> {
        self.read_id(self.id_sizes.reference_type_id_size)
    }

    /// Reads a `frameID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid width or EOF.
    pub fn read_frame_id(&mut self) -> Result<u64> {
        self.read_id(self.id_sizes.frame_id_size)
    }

    /// Reads a JDWP [`Location`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid type tag or EOF.
    pub fn read_location(&mut self) -> Result<Location> {
        let type_tag = TypeTag::from_u8(self.read_u8()?)?;
        let class_id = self.read_reference_type_id()?;
        let method_id = self.read_method_id()?;
        let index = self.read_u64()?;
        Ok(Location {
            type_tag,
            class_id,
            method_id,
            index,
        })
    }

    /// Reads a JDWP `tagged-objectID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid tag or EOF.
    pub fn read_tagged_object_id(&mut self) -> Result<TaggedObjectId> {
        let tag = Tag::from_u8(self.read_u8()?)?;
        let object_id = self.read_object_id()?;
        Ok(TaggedObjectId { tag, object_id })
    }

    /// Reads a tagged JDWP value.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid tag or EOF.
    pub fn read_tagged_value(&mut self) -> Result<TaggedValue> {
        let tag = Tag::from_u8(self.read_u8()?)?;
        self.read_value_with_tag(tag)
    }

    /// Reads a value payload given a previously read [`Tag`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on EOF.
    pub fn read_value_with_tag(&mut self, tag: Tag) -> Result<TaggedValue> {
        match tag {
            Tag::Array => Ok(TaggedValue::Array(self.read_object_id()?)),
            Tag::Byte => Ok(TaggedValue::Byte(self.read_i8()?)),
            Tag::Char => Ok(TaggedValue::Char(self.read_u16()?)),
            Tag::Object => Ok(TaggedValue::Object(self.read_object_id()?)),
            Tag::Float => Ok(TaggedValue::Float(self.read_f32()?)),
            Tag::Double => Ok(TaggedValue::Double(self.read_f64()?)),
            Tag::Int => Ok(TaggedValue::Int(self.read_i32()?)),
            Tag::Long => Ok(TaggedValue::Long(self.read_i64()?)),
            Tag::Short => Ok(TaggedValue::Short(self.read_i16()?)),
            Tag::Void => Ok(TaggedValue::Void),
            Tag::Boolean => Ok(TaggedValue::Boolean(self.read_bool()?)),
            Tag::String => Ok(TaggedValue::String(self.read_object_id()?)),
            Tag::Thread => Ok(TaggedValue::Thread(self.read_object_id()?)),
            Tag::ThreadGroup => Ok(TaggedValue::ThreadGroup(self.read_object_id()?)),
            Tag::ClassLoader => Ok(TaggedValue::ClassLoader(self.read_object_id()?)),
            Tag::ClassObject => Ok(TaggedValue::ClassObject(self.read_object_id()?)),
        }
    }

    /// Reads a JDWP `arrayregion` (used by `ArrayReference.GetValues`).
    ///
    /// Primitive arrays encode untagged values; reference arrays encode tagged values.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid tag, negative length, or EOF.
    pub fn read_array_region(&mut self) -> Result<Vec<TaggedValue>> {
        let element_tag = Tag::from_u8(self.read_u8()?)?;
        let count = self.read_count()?;
        let mut values = Vec::with_capacity(count);
        if element_tag.is_reference() {
            for _ in 0..count {
                values.push(self.read_tagged_value()?);
            }
        } else {
            for _ in 0..count {
                values.push(self.read_value_with_tag(element_tag)?);
            }
        }
        Ok(values)
    }

    /// Decodes a JDWP `Event.Composite` payload.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid suspend policy, unknown event kind, or EOF.
    pub fn read_composite_event(&mut self) -> Result<CompositeEvent> {
        let suspend_policy = SuspendPolicy::from_u8(self.read_u8()?)?;
        let count = self.read_count()?;
        let mut events = Vec::with_capacity(count);
        for _ in 0..count {
            events.push(self.read_single_event()?);
        }
        Ok(CompositeEvent {
            suspend_policy,
            events,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive decode dispatch across all 18 JDWP event variants"
    )]
    fn read_single_event(&mut self) -> Result<Event> {
        let kind = EventKind::from_u8(self.read_u8()?)?;
        let request_id = self.read_i32()?;
        match kind {
            EventKind::VmStart => Ok(Event::VmStart {
                request_id,
                thread: self.read_object_id()?,
            }),
            EventKind::SingleStep => Ok(Event::SingleStep {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::Breakpoint => Ok(Event::Breakpoint {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::MethodEntry => Ok(Event::MethodEntry {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::MethodExit => Ok(Event::MethodExit {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::MethodExitWithReturnValue => Ok(Event::MethodExitWithReturnValue {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
                value: self.read_tagged_value()?,
            }),
            EventKind::MonitorContendedEnter => Ok(Event::MonitorContendedEnter {
                request_id,
                thread: self.read_object_id()?,
                object: self.read_tagged_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::MonitorContendedEntered => Ok(Event::MonitorContendedEntered {
                request_id,
                thread: self.read_object_id()?,
                object: self.read_tagged_object_id()?,
                location: self.read_location()?,
            }),
            EventKind::MonitorWait => Ok(Event::MonitorWait {
                request_id,
                thread: self.read_object_id()?,
                object: self.read_tagged_object_id()?,
                location: self.read_location()?,
                timeout: self.read_i64()?,
            }),
            EventKind::MonitorWaited => Ok(Event::MonitorWaited {
                request_id,
                thread: self.read_object_id()?,
                object: self.read_tagged_object_id()?,
                location: self.read_location()?,
                timed_out: self.read_bool()?,
            }),
            EventKind::Exception => Ok(Event::Exception {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
                exception: self.read_tagged_object_id()?,
                catch_location: self.read_location()?,
            }),
            EventKind::ThreadStart => Ok(Event::ThreadStart {
                request_id,
                thread: self.read_object_id()?,
            }),
            EventKind::ThreadDeath => Ok(Event::ThreadDeath {
                request_id,
                thread: self.read_object_id()?,
            }),
            EventKind::ClassPrepare => Ok(Event::ClassPrepare {
                request_id,
                thread: self.read_object_id()?,
                ref_type_tag: TypeTag::from_u8(self.read_u8()?)?,
                type_id: self.read_reference_type_id()?,
                signature: self.read_string()?,
                status: ClassStatus(self.read_u32()?),
            }),
            EventKind::ClassUnload => Ok(Event::ClassUnload {
                request_id,
                signature: self.read_string()?,
            }),
            EventKind::FieldAccess => Ok(Event::FieldAccess {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
                ref_type_tag: TypeTag::from_u8(self.read_u8()?)?,
                type_id: self.read_reference_type_id()?,
                field_id: self.read_field_id()?,
                object: self.read_tagged_object_id()?,
            }),
            EventKind::FieldModification => Ok(Event::FieldModification {
                request_id,
                thread: self.read_object_id()?,
                location: self.read_location()?,
                ref_type_tag: TypeTag::from_u8(self.read_u8()?)?,
                type_id: self.read_reference_type_id()?,
                field_id: self.read_field_id()?,
                object: self.read_tagged_object_id()?,
                value_to_be: self.read_tagged_value()?,
            }),
            EventKind::VmDeath => Ok(Event::VmDeath { request_id }),
            other => Err(Error::Protocol(format!(
                "unsupported JDWP composite event kind: {other:?}"
            ))),
        }
    }
}

/// Big-endian JDWP payload encoder parameterized by [`IdSizes`].
#[derive(Debug, Clone)]
pub struct PacketWriter {
    buf: Vec<u8>,
    id_sizes: IdSizes,
}

impl PacketWriter {
    /// Creates an empty [`PacketWriter`] with the specified [`IdSizes`].
    #[must_use]
    pub fn new(id_sizes: IdSizes) -> Self {
        Self {
            buf: Vec::new(),
            id_sizes,
        }
    }

    /// Consumes the writer and returns the accumulated payload bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Returns a slice of the written payload bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Appends raw bytes.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Appends a single unsigned byte.
    pub fn write_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    /// Appends a single signed byte.
    pub fn write_i8(&mut self, value: i8) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a JDWP boolean byte (`0` or `1`).
    pub fn write_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    /// Appends a big-endian `u16`.
    pub fn write_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `i16`.
    pub fn write_i16(&mut self, value: i16) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `u32`.
    pub fn write_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `i32`.
    pub fn write_i32(&mut self, value: i32) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `u64`.
    pub fn write_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `i64`.
    pub fn write_i64(&mut self, value: i64) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `f32`.
    pub fn write_f32(&mut self, value: f32) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a big-endian `f64`.
    pub fn write_f64(&mut self, value: f64) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Appends a length-prefixed UTF-8 JDWP string.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if the string length exceeds `u32::MAX`.
    pub fn write_string(&mut self, value: &str) -> Result<()> {
        let len = u32::try_from(value.len())
            .map_err(|_| Error::Protocol("JDWP string exceeds u32::MAX bytes".to_string()))?;
        self.write_u32(len);
        self.write_bytes(value.as_bytes());
        Ok(())
    }

    /// Appends a collection length encoded as big-endian `i32`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `len` exceeds `i32::MAX`.
    pub fn write_count(&mut self, len: usize) -> Result<()> {
        let count = i32::try_from(len)
            .map_err(|_| Error::Protocol("JDWP collection count exceeds i32::MAX".to_string()))?;
        self.write_i32(count);
        Ok(())
    }

    /// Appends a variable-width big-endian JDWP ID of `width` bytes (`1..=8`).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if `width` is `0` or `> 8`.
    pub fn write_id(&mut self, value: u64, width: u8) -> Result<()> {
        if width == 0 || width > 8 {
            return Err(Error::Protocol(format!("invalid JDWP ID width: {width}")));
        }
        let be = value.to_be_bytes();
        let start = 8usize.saturating_sub(usize::from(width));
        let slice = be
            .get(start..)
            .ok_or_else(|| Error::Protocol(format!("invalid JDWP ID width: {width}")))?;
        self.write_bytes(slice);
        Ok(())
    }

    /// Appends a `fieldID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured width.
    pub fn write_field_id(&mut self, id: u64) -> Result<()> {
        self.write_id(id, self.id_sizes.field_id_size)
    }

    /// Appends a `methodID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured width.
    pub fn write_method_id(&mut self, id: u64) -> Result<()> {
        self.write_id(id, self.id_sizes.method_id_size)
    }

    /// Appends an `objectID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured width.
    pub fn write_object_id(&mut self, id: u64) -> Result<()> {
        self.write_id(id, self.id_sizes.object_id_size)
    }

    /// Appends a `referenceTypeID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured width.
    pub fn write_reference_type_id(&mut self, id: u64) -> Result<()> {
        self.write_id(id, self.id_sizes.reference_type_id_size)
    }

    /// Appends a `frameID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured width.
    pub fn write_frame_id(&mut self, id: u64) -> Result<()> {
        self.write_id(id, self.id_sizes.frame_id_size)
    }

    /// Appends a JDWP [`Location`].
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured ID width.
    pub fn write_location(&mut self, location: Location) -> Result<()> {
        self.write_u8(location.type_tag.as_u8());
        self.write_reference_type_id(location.class_id)?;
        self.write_method_id(location.method_id)?;
        self.write_u64(location.index);
        Ok(())
    }

    /// Appends a JDWP `tagged-objectID`.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured ID width.
    pub fn write_tagged_object_id(&mut self, value: TaggedObjectId) -> Result<()> {
        self.write_u8(value.tag.as_u8());
        self.write_object_id(value.object_id)
    }

    /// Appends a tagged JDWP value.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured ID width.
    pub fn write_tagged_value(&mut self, value: &TaggedValue) -> Result<()> {
        self.write_u8(value.tag().as_u8());
        self.write_untagged_value(&value.to_untagged())
    }

    /// Appends an untagged JDWP value payload.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] on invalid configured ID width.
    pub fn write_untagged_value(&mut self, value: &UntaggedValue) -> Result<()> {
        match *value {
            UntaggedValue::Object(id) => self.write_object_id(id)?,
            UntaggedValue::Byte(v) => self.write_i8(v),
            UntaggedValue::Char(v) => self.write_u16(v),
            UntaggedValue::Float(v) => self.write_f32(v),
            UntaggedValue::Double(v) => self.write_f64(v),
            UntaggedValue::Int(v) => self.write_i32(v),
            UntaggedValue::Long(v) => self.write_i64(v),
            UntaggedValue::Short(v) => self.write_i16(v),
            UntaggedValue::Void => {}
            UntaggedValue::Boolean(v) => self.write_bool(v),
        }
        Ok(())
    }

    /// Appends a JDWP `EventRequest.Set` modifier.
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if a string or ID cannot be encoded.
    pub fn write_event_modifier(&mut self, modifier: &EventModifier) -> Result<()> {
        match modifier {
            EventModifier::Count { count } => {
                self.write_u8(1);
                self.write_i32(*count);
            }
            EventModifier::Conditional { expr_id } => {
                self.write_u8(2);
                self.write_i32(*expr_id);
            }
            EventModifier::ThreadOnly { thread } => {
                self.write_u8(3);
                self.write_object_id(*thread)?;
            }
            EventModifier::ClassOnly { clazz } => {
                self.write_u8(4);
                self.write_reference_type_id(*clazz)?;
            }
            EventModifier::ClassMatch { class_pattern } => {
                self.write_u8(5);
                self.write_string(class_pattern)?;
            }
            EventModifier::ClassExclude { class_pattern } => {
                self.write_u8(6);
                self.write_string(class_pattern)?;
            }
            EventModifier::LocationOnly { location } => {
                self.write_u8(7);
                self.write_location(*location)?;
            }
            EventModifier::ExceptionOnly {
                exception_or_null,
                caught,
                uncaught,
            } => {
                self.write_u8(8);
                self.write_reference_type_id(*exception_or_null)?;
                self.write_bool(*caught);
                self.write_bool(*uncaught);
            }
            EventModifier::FieldOnly {
                declaring,
                field_id,
            } => {
                self.write_u8(9);
                self.write_reference_type_id(*declaring)?;
                self.write_field_id(*field_id)?;
            }
            EventModifier::Step {
                thread,
                size,
                depth,
            } => {
                self.write_u8(10);
                self.write_object_id(*thread)?;
                self.write_i32(size.as_i32());
                self.write_i32(depth.as_i32());
            }
            EventModifier::InstanceOnly { instance } => {
                self.write_u8(11);
                self.write_object_id(*instance)?;
            }
            EventModifier::SourceNameMatch {
                source_name_pattern,
            } => {
                self.write_u8(12);
                self.write_string(source_name_pattern)?;
            }
            EventModifier::PlatformThreadsOnly => {
                self.write_u8(13);
            }
        }
        Ok(())
    }

    /// Encodes a [`CompositeEvent`] payload (useful for servers and in-memory testing).
    ///
    /// # Errors
    /// Returns [`Error::Protocol`] if any nested string, count, or ID cannot be encoded.
    pub fn write_composite_event(&mut self, composite: &CompositeEvent) -> Result<()> {
        self.write_u8(composite.suspend_policy.as_u8());
        self.write_count(composite.events.len())?;
        for event in &composite.events {
            self.write_single_event(event)?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive encode dispatch across all 18 JDWP event variants"
    )]
    fn write_single_event(&mut self, event: &Event) -> Result<()> {
        self.write_u8(event.kind().as_u8());
        self.write_i32(event.request_id());
        match event {
            Event::VmStart { thread, .. }
            | Event::ThreadStart { thread, .. }
            | Event::ThreadDeath { thread, .. } => self.write_object_id(*thread)?,
            Event::SingleStep {
                thread, location, ..
            }
            | Event::Breakpoint {
                thread, location, ..
            }
            | Event::MethodEntry {
                thread, location, ..
            }
            | Event::MethodExit {
                thread, location, ..
            } => {
                self.write_object_id(*thread)?;
                self.write_location(*location)?;
            }
            Event::MethodExitWithReturnValue {
                thread,
                location,
                value,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_location(*location)?;
                self.write_tagged_value(value)?;
            }
            Event::MonitorContendedEnter {
                thread,
                object,
                location,
                ..
            }
            | Event::MonitorContendedEntered {
                thread,
                object,
                location,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_tagged_object_id(*object)?;
                self.write_location(*location)?;
            }
            Event::MonitorWait {
                thread,
                object,
                location,
                timeout,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_tagged_object_id(*object)?;
                self.write_location(*location)?;
                self.write_i64(*timeout);
            }
            Event::MonitorWaited {
                thread,
                object,
                location,
                timed_out,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_tagged_object_id(*object)?;
                self.write_location(*location)?;
                self.write_bool(*timed_out);
            }
            Event::Exception {
                thread,
                location,
                exception,
                catch_location,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_location(*location)?;
                self.write_tagged_object_id(*exception)?;
                self.write_location(*catch_location)?;
            }
            Event::ClassPrepare {
                thread,
                ref_type_tag,
                type_id,
                signature,
                status,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_u8(ref_type_tag.as_u8());
                self.write_reference_type_id(*type_id)?;
                self.write_string(signature)?;
                self.write_u32(status.0);
            }
            Event::ClassUnload { signature, .. } => self.write_string(signature)?,
            Event::FieldAccess {
                thread,
                location,
                ref_type_tag,
                type_id,
                field_id,
                object,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_location(*location)?;
                self.write_u8(ref_type_tag.as_u8());
                self.write_reference_type_id(*type_id)?;
                self.write_field_id(*field_id)?;
                self.write_tagged_object_id(*object)?;
            }
            Event::FieldModification {
                thread,
                location,
                ref_type_tag,
                type_id,
                field_id,
                object,
                value_to_be,
                ..
            } => {
                self.write_object_id(*thread)?;
                self.write_location(*location)?;
                self.write_u8(ref_type_tag.as_u8());
                self.write_reference_type_id(*type_id)?;
                self.write_field_id(*field_id)?;
                self.write_tagged_object_id(*object)?;
                self.write_tagged_value(value_to_be)?;
            }
            Event::VmDeath { .. } => {}
        }
        Ok(())
    }
}

/// Converts a Java source type name (such as `java.lang.String`, `int`, or `int[][]`) into a JNI
/// type signature (`Ljava/lang/String;`, `I`, `[[I`).
#[must_use]
pub fn class_name_to_signature(name: &str) -> String {
    let mut trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut dims = 0usize;
    while let Some(stripped) = trimmed.strip_suffix("[]") {
        dims += 1;
        trimmed = stripped.trim_end();
    }
    let mut out = String::with_capacity(dims + trimmed.len() + 2);
    for _ in 0..dims {
        out.push('[');
    }
    match trimmed {
        "boolean" => out.push('Z'),
        "byte" => out.push('B'),
        "char" => out.push('C'),
        "short" => out.push('S'),
        "int" => out.push('I'),
        "long" => out.push('J'),
        "float" => out.push('F'),
        "double" => out.push('D'),
        "void" => out.push('V'),
        other if other.starts_with('[') || (other.starts_with('L') && other.ends_with(';')) => {
            out.push_str(other);
        }
        other => {
            out.push('L');
            for ch in other.chars() {
                out.push(if ch == '.' { '/' } else { ch });
            }
            out.push(';');
        }
    }
    out
}

/// Converts a JNI type signature (`Ljava/lang/String;`, `[I`, `Z`, `V`) into a Java source type
/// name (`java.lang.String`, `int[]`, `boolean`, `void`).
#[must_use]
pub fn signature_to_type_name(signature: &str) -> String {
    let mut dims = 0usize;
    let mut rest = signature;
    while let Some(stripped) = rest.strip_prefix('[') {
        dims += 1;
        rest = stripped;
    }
    let base = match rest {
        "B" => "byte".to_string(),
        "C" => "char".to_string(),
        "D" => "double".to_string(),
        "F" => "float".to_string(),
        "I" => "int".to_string(),
        "J" => "long".to_string(),
        "S" => "short".to_string(),
        "Z" => "boolean".to_string(),
        "V" => "void".to_string(),
        other => other
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .map_or_else(|| other.to_string(), |inner| inner.replace('/', ".")),
    };
    if dims == 0 {
        return base;
    }
    let mut out = String::with_capacity(base.len() + dims * 2);
    out.push_str(&base);
    for _ in 0..dims {
        out.push_str("[]");
    }
    out
}

/// Parses a JNI method descriptor (such as `(ILjava/lang/String;)Z`) into parameter type names and
/// return type name.
#[must_use]
pub fn parse_method_signature(descriptor: &str) -> Option<(Vec<String>, String)> {
    let rest = descriptor.strip_prefix('(')?;
    let (params_str, ret_str) = rest.split_once(')')?;
    let mut params = Vec::new();
    let mut cursor = params_str;
    while !cursor.is_empty() {
        let (elem, next) = split_next_jni_type(cursor)?;
        params.push(signature_to_type_name(elem));
        cursor = next;
    }
    Some((params, signature_to_type_name(ret_str)))
}

/// Parses a JNI method descriptor into parameter [`Tag`]s and return [`Tag`].
#[must_use]
pub fn parse_method_param_tags(descriptor: &str) -> Option<(Vec<Tag>, Tag)> {
    let body = descriptor.strip_prefix('(')?;
    let (params_str, ret_str) = body.split_once(')')?;
    let mut params = Vec::new();
    let mut cursor = params_str;
    while !cursor.is_empty() {
        let (elem, next) = split_next_jni_type(cursor)?;
        params.push(Tag::from_signature(elem)?);
        cursor = next;
    }
    let return_tag = Tag::from_signature(ret_str)?;
    Some((params, return_tag))
}

fn split_next_jni_type(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while bytes.get(idx).copied() == Some(b'[') {
        idx += 1;
    }
    let first = bytes.get(idx).copied()?;
    let end = if first == b'L' {
        let semi = input.get(idx..)?.find(';')?;
        idx + semi + 1
    } else {
        idx + 1
    };
    Some((input.get(..end)?, input.get(end..)?))
}

/// Tests whether a fully qualified Java class name matches a JDB/JDWP class pattern.
///
/// Patterns may have a leading `*`, a trailing `*`, be `*`, or match an exact class name.
#[must_use]
pub fn class_pattern_matches(pattern: &str, class_name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return class_name.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return class_name.ends_with(suffix);
    }
    pattern == class_name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_packet_command_roundtrip() {
        let cmd = CommandPacket::new(42, CommandSet::VirtualMachine, 7, vec![1, 2, 3, 4]);
        let packet = Packet::Command(cmd.clone());
        let encoded = packet.encode().expect("encode");
        assert_eq!(encoded.len(), HEADER_LEN + 4);
        let decoded = Packet::decode(&encoded).expect("decode");
        assert_eq!(decoded, Packet::Command(cmd));
        assert_eq!(decoded.id(), 42);
    }

    #[test]
    fn test_packet_reply_roundtrip() {
        let reply = ReplyPacket::err(99, ErrorCode::InvalidLocation);
        let encoded = Packet::Reply(reply.clone()).encode().expect("encode");
        let decoded = Packet::decode(&encoded).expect("decode");
        assert_eq!(decoded, Packet::Reply(reply));
    }

    #[test]
    fn test_all_error_codes_roundtrip() {
        let codes = [
            0, 10, 11, 12, 13, 14, 15, 20, 21, 22, 23, 24, 25, 30, 31, 32, 33, 34, 35, 40, 41, 50,
            51, 52, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 99, 100, 101, 102, 103,
            110, 111, 112, 113, 115, 500, 502, 503, 504, 506, 507, 508, 509, 510, 511, 512, 9999,
        ];
        for raw in codes {
            let parsed = ErrorCode::from_u16(raw);
            assert_eq!(parsed.as_u16(), raw);
            assert_ne!(parsed.to_string(), "");
        }
        assert!(ErrorCode::None.is_ok());
        assert!(!ErrorCode::VmDead.is_ok());
    }

    #[test]
    fn test_all_command_sets() {
        let sets = [
            1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 64,
        ];
        for raw in sets {
            let set = CommandSet::from_u8(raw).expect("valid command set");
            assert_eq!(set.as_u8(), raw);
            assert_ne!(set.to_string(), "");
        }
        assert!(CommandSet::from_u8(7).is_none());
    }

    #[test]
    fn test_values_and_modifiers_roundtrip() {
        let sizes = IdSizes {
            field_id_size: 4,
            method_id_size: 4,
            object_id_size: 8,
            reference_type_id_size: 8,
            frame_id_size: 8,
        };
        let mut w = PacketWriter::new(sizes);
        let values = vec![
            TaggedValue::Byte(-5),
            TaggedValue::Char(u16::from(b'A')),
            TaggedValue::Short(-1234),
            TaggedValue::Int(0x1234_5678),
            TaggedValue::Long(-9_876_543_210),
            TaggedValue::Float(1.5),
            TaggedValue::Double(2.75),
            TaggedValue::Boolean(true),
            TaggedValue::Void,
            TaggedValue::Object(0xAABB_CCDD),
            TaggedValue::String(0x1122),
            TaggedValue::Array(0x3344),
            TaggedValue::Thread(0x5566),
            TaggedValue::ThreadGroup(0x7788),
            TaggedValue::ClassLoader(0x99AA),
            TaggedValue::ClassObject(0xBBCC),
        ];
        for val in &values {
            w.write_tagged_value(val).expect("write value");
        }
        let loc = Location {
            type_tag: TypeTag::Class,
            class_id: 100,
            method_id: 200,
            index: 12,
        };
        w.write_location(loc).expect("write location");

        let bytes = w.into_bytes();
        let mut r = PacketReader::new(&bytes, sizes);
        for expected in &values {
            let actual = r.read_tagged_value().expect("read value");
            assert_eq!(&actual, expected);
        }
        assert_eq!(r.read_location().expect("read location"), loc);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn test_all_13_event_modifiers_encode() {
        let sizes = IdSizes::default();
        let loc = Location {
            type_tag: TypeTag::Class,
            class_id: 1,
            method_id: 2,
            index: 3,
        };
        let modifiers = vec![
            EventModifier::Count { count: 1 },
            EventModifier::Conditional { expr_id: 2 },
            EventModifier::ThreadOnly { thread: 3 },
            EventModifier::ClassOnly { clazz: 4 },
            EventModifier::ClassMatch {
                class_pattern: "com.example.*".to_string(),
            },
            EventModifier::ClassExclude {
                class_pattern: "java.*".to_string(),
            },
            EventModifier::LocationOnly { location: loc },
            EventModifier::ExceptionOnly {
                exception_or_null: 0,
                caught: true,
                uncaught: true,
            },
            EventModifier::FieldOnly {
                declaring: 5,
                field_id: 6,
            },
            EventModifier::Step {
                thread: 7,
                size: StepSize::Line,
                depth: StepDepth::Over,
            },
            EventModifier::InstanceOnly { instance: 8 },
            EventModifier::SourceNameMatch {
                source_name_pattern: "*.java".to_string(),
            },
            EventModifier::PlatformThreadsOnly,
        ];
        let mut w = PacketWriter::new(sizes);
        for m in &modifiers {
            w.write_event_modifier(m).expect("encode modifier");
        }
        assert_ne!(w.into_bytes(), [] as [u8; 0]);
    }

    #[test]
    fn test_composite_event_roundtrip() {
        let sizes = IdSizes::default();
        let loc = Location {
            type_tag: TypeTag::Class,
            class_id: 10,
            method_id: 20,
            index: 30,
        };
        let obj = TaggedObjectId {
            tag: Tag::Object,
            object_id: 99,
        };
        let composite = CompositeEvent {
            suspend_policy: SuspendPolicy::All,
            events: vec![
                Event::VmStart {
                    request_id: 0,
                    thread: 1,
                },
                Event::Breakpoint {
                    request_id: 2,
                    thread: 1,
                    location: loc,
                },
                Event::SingleStep {
                    request_id: 3,
                    thread: 1,
                    location: loc,
                },
                Event::ClassPrepare {
                    request_id: 4,
                    thread: 1,
                    ref_type_tag: TypeTag::Class,
                    type_id: 10,
                    signature: "LTest;".to_string(),
                    status: ClassStatus(ClassStatus::PREPARED | ClassStatus::VERIFIED),
                },
                Event::FieldModification {
                    request_id: 5,
                    thread: 1,
                    location: loc,
                    ref_type_tag: TypeTag::Class,
                    type_id: 10,
                    field_id: 7,
                    object: obj,
                    value_to_be: TaggedValue::Int(42),
                },
                Event::Exception {
                    request_id: 6,
                    thread: 1,
                    location: loc,
                    exception: obj,
                    catch_location: Location {
                        type_tag: TypeTag::Class,
                        class_id: 0,
                        method_id: 0,
                        index: 0,
                    },
                },
                Event::MethodExitWithReturnValue {
                    request_id: 7,
                    thread: 1,
                    location: loc,
                    value: TaggedValue::Boolean(true),
                },
                Event::VmDeath { request_id: 0 },
            ],
        };
        let mut w = PacketWriter::new(sizes);
        w.write_composite_event(&composite)
            .expect("encode composite");
        let bytes = w.into_bytes();
        let mut r = PacketReader::new(&bytes, sizes);
        let decoded = r.read_composite_event().expect("decode composite");
        assert_eq!(decoded, composite);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn test_jni_signature_helpers() {
        assert_eq!(
            class_name_to_signature("java.lang.String"),
            "Ljava/lang/String;"
        );
        assert_eq!(class_name_to_signature("int"), "I");
        assert_eq!(class_name_to_signature("int[][]"), "[[I");
        assert_eq!(
            class_name_to_signature("java.lang.Object[]"),
            "[Ljava/lang/Object;"
        );

        assert_eq!(
            signature_to_type_name("Ljava/lang/String;"),
            "java.lang.String"
        );
        assert_eq!(signature_to_type_name("[[I"), "int[][]");
        assert_eq!(signature_to_type_name("V"), "void");

        let (params, ret) =
            parse_method_signature("(I[Ljava/lang/String;Z)J").expect("parse method");
        assert_eq!(params, vec!["int", "java.lang.String[]", "boolean"]);
        assert_eq!(ret, "long");

        let (tags, ret_tag) =
            parse_method_param_tags("(I[Ljava/lang/String;Z)V").expect("parse tags");
        assert_eq!(tags, vec![Tag::Int, Tag::Array, Tag::Boolean]);
        assert_eq!(ret_tag, Tag::Void);

        assert!(class_pattern_matches("java.*", "java.lang.String"));
        assert!(!class_pattern_matches("java.*", "javax.swing.JFrame"));
        assert!(class_pattern_matches("*.String", "java.lang.String"));
        assert!(class_pattern_matches("*", "Main"));
    }

    #[test]
    fn test_array_region_primitive_and_object() {
        let sizes = IdSizes::default();
        // Primitive int[] region: element tag 'I', count 3, untagged ints.
        let mut pw = PacketWriter::new(sizes);
        pw.write_u8(Tag::Int.as_u8());
        pw.write_i32(3);
        pw.write_i32(10);
        pw.write_i32(20);
        pw.write_i32(30);
        let bytes = pw.into_bytes();
        let mut pr = PacketReader::new(&bytes, sizes);
        assert_eq!(
            pr.read_array_region().expect("prim array"),
            vec![
                TaggedValue::Int(10),
                TaggedValue::Int(20),
                TaggedValue::Int(30)
            ]
        );

        // Reference Object[] region: element tag 'L', count 2, tagged values (String + null).
        let mut ow = PacketWriter::new(sizes);
        ow.write_u8(Tag::Object.as_u8());
        ow.write_i32(2);
        ow.write_tagged_value(&TaggedValue::String(42))
            .expect("str");
        ow.write_tagged_value(&TaggedValue::Object(0))
            .expect("null");
        let obytes = ow.into_bytes();
        let mut or = PacketReader::new(&obytes, sizes);
        assert_eq!(
            or.read_array_region().expect("obj array"),
            vec![TaggedValue::String(42), TaggedValue::Object(0)]
        );
    }

    #[test]
    fn test_decode_rejects_malformed_packets() {
        assert!(Packet::decode(&[0u8; 4]).is_err());
        let mut bad_len = [0u8; 11];
        bad_len[3] = 5; // < 11
        assert!(Packet::decode(&bad_len).is_err());
        bad_len[3] = 20; // mismatch
        assert!(Packet::decode(&bad_len).is_err());
    }
}
