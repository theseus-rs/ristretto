//! JDWP wire protocol constants, packet structures, and big-endian reader/writer codecs.

use crate::Error::InternalError;
use crate::Result;

/// 14-byte JDWP connection handshake banner.
pub const JDWP_HANDSHAKE: &[u8; 14] = b"JDWP-Handshake";

/// Fixed byte length of a JDWP packet header.
pub const HEADER_SIZE: usize = 11;

/// Fixed byte width for all JDWP object/type/field/method/frame identifiers.
pub const ID_SIZE: i32 = 8;

/// Packet flag indicating a command packet.
pub const FLAGS_NONE: u8 = 0x00;

/// Packet flag indicating a reply packet.
pub const FLAGS_REPLY: u8 = 0x80;

/// JDWP command set identifiers.
pub mod command_set {
    /// `VirtualMachine` command set (1).
    pub const VIRTUAL_MACHINE: u8 = 1;
    /// `ReferenceType` command set (2).
    pub const REFERENCE_TYPE: u8 = 2;
    /// `ClassType` command set (3).
    pub const CLASS_TYPE: u8 = 3;
    /// `ArrayType` command set (4).
    pub const ARRAY_TYPE: u8 = 4;
    /// `InterfaceType` command set (5).
    pub const INTERFACE_TYPE: u8 = 5;
    /// `Method` command set (6).
    pub const METHOD: u8 = 6;
    /// `Field` command set (8).
    pub const FIELD: u8 = 8;
    /// `ObjectReference` command set (9).
    pub const OBJECT_REFERENCE: u8 = 9;
    /// `StringReference` command set (10).
    pub const STRING_REFERENCE: u8 = 10;
    /// `ThreadReference` command set (11).
    pub const THREAD_REFERENCE: u8 = 11;
    /// `ThreadGroupReference` command set (12).
    pub const THREAD_GROUP_REFERENCE: u8 = 12;
    /// `ArrayReference` command set (13).
    pub const ARRAY_REFERENCE: u8 = 13;
    /// `ClassLoaderReference` command set (14).
    pub const CLASS_LOADER_REFERENCE: u8 = 14;
    /// `EventRequest` command set (15).
    pub const EVENT_REQUEST: u8 = 15;
    /// `StackFrame` command set (16).
    pub const STACK_FRAME: u8 = 16;
    /// `ClassObjectReference` command set (17).
    pub const CLASS_OBJECT_REFERENCE: u8 = 17;
    /// `ModuleReference` command set (18).
    pub const MODULE_REFERENCE: u8 = 18;
    /// `Event` command set (64).
    pub const EVENT: u8 = 64;
}

/// Standard JDWP reply error codes.
pub mod error_code {
    /// No error occurred.
    pub const NONE: u16 = 0;
    /// Invalid thread.
    pub const INVALID_THREAD: u16 = 10;
    /// Invalid thread group.
    pub const INVALID_THREAD_GROUP: u16 = 11;
    /// Invalid priority.
    pub const INVALID_PRIORITY: u16 = 12;
    /// Thread is not suspended.
    pub const THREAD_NOT_SUSPENDED: u16 = 13;
    /// Thread is already suspended.
    pub const THREAD_SUSPENDED: u16 = 14;
    /// Thread is not alive.
    pub const THREAD_NOT_ALIVE: u16 = 15;
    /// Invalid object ID.
    pub const INVALID_OBJECT: u16 = 20;
    /// Invalid class/reference type ID.
    pub const INVALID_CLASS: u16 = 21;
    /// Class has not been prepared.
    pub const CLASS_NOT_PREPARED: u16 = 22;
    /// Invalid method ID.
    pub const INVALID_METHODID: u16 = 23;
    /// Invalid location.
    pub const INVALID_LOCATION: u16 = 24;
    /// Invalid field ID.
    pub const INVALID_FIELDID: u16 = 25;
    /// Invalid module ID.
    pub const INVALID_MODULE: u16 = 26;
    /// Invalid frame ID.
    pub const INVALID_FRAMEID: u16 = 30;
    /// No more frames on stack.
    pub const NO_MORE_FRAMES: u16 = 31;
    /// Frame cannot be inspected or modified.
    pub const OPAQUE_FRAME: u16 = 32;
    /// Frame is not the current top frame.
    pub const NOT_CURRENT_FRAME: u16 = 33;
    /// Type mismatch.
    pub const TYPE_MISMATCH: u16 = 34;
    /// Invalid local variable slot.
    pub const INVALID_SLOT: u16 = 35;
    /// Duplicate item.
    pub const DUPLICATE: u16 = 40;
    /// Requested item not found.
    pub const NOT_FOUND: u16 = 41;
    /// Invalid monitor.
    pub const INVALID_MONITOR: u16 = 50;
    /// Thread does not own monitor.
    pub const NOT_MONITOR_OWNER: u16 = 51;
    /// Interrupted.
    pub const INTERRUPT: u16 = 52;
    /// Invalid class file format.
    pub const INVALID_CLASS_FORMAT: u16 = 60;
    /// Circular class definition.
    pub const CIRCULAR_CLASS_DEFINITION: u16 = 61;
    /// Bytecode verification failed.
    pub const FAILS_VERIFICATION: u16 = 62;
    /// Adding methods not supported in redefinition.
    pub const ADD_METHOD_NOT_IMPLEMENTED: u16 = 63;
    /// Schema changes not supported in redefinition.
    pub const SCHEMA_CHANGE_NOT_IMPLEMENTED: u16 = 64;
    /// Invalid type state.
    pub const INVALID_TYPESTATE: u16 = 65;
    /// Hierarchy changes not supported in redefinition.
    pub const HIERARCHY_CHANGE_NOT_IMPLEMENTED: u16 = 66;
    /// Deleting methods not supported in redefinition.
    pub const DELETE_METHOD_NOT_IMPLEMENTED: u16 = 67;
    /// Unsupported class file version.
    pub const UNSUPPORTED_VERSION: u16 = 68;
    /// Class names do not match.
    pub const NAMES_DONT_MATCH: u16 = 69;
    /// Class modifier changes not supported in redefinition.
    pub const CLASS_MODIFIERS_CHANGE_NOT_IMPLEMENTED: u16 = 70;
    /// Method modifier changes not supported in redefinition.
    pub const METHOD_MODIFIERS_CHANGE_NOT_IMPLEMENTED: u16 = 71;
    /// Capability or command not implemented.
    pub const NOT_IMPLEMENTED: u16 = 99;
    /// Null pointer.
    pub const NULL_POINTER: u16 = 100;
    /// Requested debug info is absent.
    pub const ABSENT_INFORMATION: u16 = 101;
    /// Invalid event type.
    pub const INVALID_EVENT_TYPE: u16 = 102;
    /// Illegal argument.
    pub const ILLEGAL_ARGUMENT: u16 = 103;
    /// Out of memory.
    pub const OUT_OF_MEMORY: u16 = 110;
    /// Access denied.
    pub const ACCESS_DENIED: u16 = 111;
    /// VM has terminated.
    pub const VM_DEAD: u16 = 112;
    /// Internal error.
    pub const INTERNAL: u16 = 113;
    /// Unattached thread.
    pub const UNATTACHED_THREAD: u16 = 115;
    /// Invalid value tag.
    pub const INVALID_TAG: u16 = 500;
    /// Thread is already performing an invocation.
    pub const ALREADY_INVOKING: u16 = 502;
    /// Invalid array index.
    pub const INVALID_INDEX: u16 = 503;
    /// Invalid length.
    pub const INVALID_LENGTH: u16 = 504;
    /// Invalid string ID.
    pub const INVALID_STRING: u16 = 506;
    /// Invalid class loader ID.
    pub const INVALID_CLASS_LOADER: u16 = 507;
    /// Invalid array ID.
    pub const INVALID_ARRAY: u16 = 508;
    /// Native method cannot supply requested info.
    pub const NATIVE_METHOD: u16 = 511;
    /// Invalid event count modifier.
    pub const INVALID_COUNT: u16 = 512;
}

/// JDWP value type tags.
pub mod tag {
    /// Array object (`'['`).
    pub const ARRAY: u8 = b'[';
    /// Primitive byte (`'B'`).
    pub const BYTE: u8 = b'B';
    /// Primitive char (`'C'`).
    pub const CHAR: u8 = b'C';
    /// Object reference (`'L'`).
    pub const OBJECT: u8 = b'L';
    /// Primitive float (`'F'`).
    pub const FLOAT: u8 = b'F';
    /// Primitive double (`'D'`).
    pub const DOUBLE: u8 = b'D';
    /// Primitive int (`'I'`).
    pub const INT: u8 = b'I';
    /// Primitive long (`'J'`).
    pub const LONG: u8 = b'J';
    /// Primitive short (`'S'`).
    pub const SHORT: u8 = b'S';
    /// Void (`'V'`).
    pub const VOID: u8 = b'V';
    /// Primitive boolean (`'Z'`).
    pub const BOOLEAN: u8 = b'Z';
    /// `java.lang.String` reference (`'s'`).
    pub const STRING: u8 = b's';
    /// `java.lang.Thread` reference (`'t'`).
    pub const THREAD: u8 = b't';
    /// `java.lang.ThreadGroup` reference (`'g'`).
    pub const THREAD_GROUP: u8 = b'g';
    /// `java.lang.ClassLoader` reference (`'l'`).
    pub const CLASS_LOADER: u8 = b'l';
    /// `java.lang.Class` reference (`'c'`).
    pub const CLASS_OBJECT: u8 = b'c';

    /// Returns `true` if `value_tag` represents a primitive (non-reference) JVM value.
    #[must_use]
    pub const fn is_primitive(value_tag: u8) -> bool {
        matches!(
            value_tag,
            BYTE | CHAR | FLOAT | DOUBLE | INT | LONG | SHORT | BOOLEAN | VOID
        )
    }
}

/// JDWP reference type tags (`TypeTag`).
pub mod type_tag {
    /// Ordinary class (`1`).
    pub const CLASS: u8 = 1;
    /// Interface (`2`).
    pub const INTERFACE: u8 = 2;
    /// Array class (`3`).
    pub const ARRAY: u8 = 3;
}

/// JDWP event kinds (`EventKind`).
pub mod event_kind {
    /// Single-step event (`1`).
    pub const SINGLE_STEP: u8 = 1;
    /// Breakpoint hit event (`2`).
    pub const BREAKPOINT: u8 = 2;
    /// Frame pop event (`3`).
    pub const FRAME_POP: u8 = 3;
    /// Exception thrown event (`4`).
    pub const EXCEPTION: u8 = 4;
    /// User-defined event (`5`).
    pub const USER_DEFINED: u8 = 5;
    /// Thread start event (`6`).
    pub const THREAD_START: u8 = 6;
    /// Thread death event (`7`).
    pub const THREAD_DEATH: u8 = 7;
    /// Class prepare event (`8`).
    pub const CLASS_PREPARE: u8 = 8;
    /// Class unload event (`9`).
    pub const CLASS_UNLOAD: u8 = 9;
    /// Class load event (`10`).
    pub const CLASS_LOAD: u8 = 10;
    /// Field access event (`20`).
    pub const FIELD_ACCESS: u8 = 20;
    /// Field modification event (`21`).
    pub const FIELD_MODIFICATION: u8 = 21;
    /// Exception catch event (`30`).
    pub const EXCEPTION_CATCH: u8 = 30;
    /// Method entry event (`40`).
    pub const METHOD_ENTRY: u8 = 40;
    /// Method exit event (`41`).
    pub const METHOD_EXIT: u8 = 41;
    /// Method exit with return value event (`42`).
    pub const METHOD_EXIT_WITH_RETURN_VALUE: u8 = 42;
    /// Monitor contended enter event (`43`).
    pub const MONITOR_CONTENDED_ENTER: u8 = 43;
    /// Monitor contended entered event (`44`).
    pub const MONITOR_CONTENDED_ENTERED: u8 = 44;
    /// Monitor wait event (`45`).
    pub const MONITOR_WAIT: u8 = 45;
    /// Monitor waited event (`46`).
    pub const MONITOR_WAITED: u8 = 46;
    /// VM start event (`90`).
    pub const VM_START: u8 = 90;
    /// VM death event (`99`).
    pub const VM_DEATH: u8 = 99;
}

/// JDWP suspend policies (`SuspendPolicy`).
pub mod suspend_policy {
    /// Do not suspend any threads (`0`).
    pub const NONE: u8 = 0;
    /// Suspend only the event thread (`1`).
    pub const EVENT_THREAD: u8 = 1;
    /// Suspend all threads in the VM (`2`).
    pub const ALL: u8 = 2;
}

/// JDWP thread status codes (`ThreadStatus`).
pub mod thread_status {
    /// Thread has terminated (`0`).
    pub const ZOMBIE: i32 = 0;
    /// Thread is running/runnable (`1`).
    pub const RUNNING: i32 = 1;
    /// Thread is sleeping (`2`).
    pub const SLEEPING: i32 = 2;
    /// Thread is blocked on a monitor (`3`).
    pub const MONITOR: i32 = 3;
    /// Thread is waiting (`4`).
    pub const WAIT: i32 = 4;
}

/// JDWP thread suspend status flags (`SuspendStatus`).
pub mod suspend_status {
    /// Thread is suspended (`1`).
    pub const SUSPENDED: i32 = 1;
}

/// JDWP method invocation option flags (`InvokeOptions`).
pub mod invoke_options {
    /// Resume only the target thread during invocation (`0x01`).
    pub const SINGLE_THREADED: i32 = 0x01;
    /// Invoke the method non-virtually (`0x02`).
    pub const NONVIRTUAL: i32 = 0x02;
}

/// JDWP `EventRequest.Set` modifier kind constants.
pub mod modifier_kind {
    /// Count filter (`1`).
    pub const COUNT: u8 = 1;
    /// Conditional filter (`2`).
    pub const CONDITIONAL: u8 = 2;
    /// Thread-only filter (`3`).
    pub const THREAD_ONLY: u8 = 3;
    /// Class-only filter (`4`).
    pub const CLASS_ONLY: u8 = 4;
    /// Class-match glob filter (`5`).
    pub const CLASS_MATCH: u8 = 5;
    /// Class-exclude glob filter (`6`).
    pub const CLASS_EXCLUDE: u8 = 6;
    /// Exact location filter (`7`).
    pub const LOCATION_ONLY: u8 = 7;
    /// Exception filter (`8`).
    pub const EXCEPTION_ONLY: u8 = 8;
    /// Field filter (`9`).
    pub const FIELD_ONLY: u8 = 9;
    /// Step filter (`10`).
    pub const STEP: u8 = 10;
    /// Instance filter (`11`).
    pub const INSTANCE_ONLY: u8 = 11;
    /// Source name glob filter (`12`).
    pub const SOURCE_NAME_MATCH: u8 = 12;
    /// Platform-threads-only filter (`13`).
    pub const PLATFORM_THREADS_ONLY: u8 = 13;
}

/// Decoded JDWP location triple (`typeTag`, `classID`, `methodID`, `index`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct JdwpLocation {
    /// Reference type tag (`1` = class, `2` = interface, `3` = array).
    pub type_tag: u8,
    /// `ReferenceTypeID` of the declaring class.
    pub class_id: u64,
    /// `MethodID` of the method.
    pub method_id: u64,
    /// Bytecode offset (`0` or `-1` as `u64::MAX` for native/uninitialized).
    pub index: u64,
}

/// Decoded JDWP command packet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandPacket {
    /// Unique packet identifier.
    pub id: u32,
    /// Packet flags (expected `0x00`).
    pub flags: u8,
    /// Command set number.
    pub command_set: u8,
    /// Command number within the set.
    pub command: u8,
    /// Command payload bytes.
    pub data: Vec<u8>,
}

impl CommandPacket {
    /// Encodes this command packet (with 11-byte big-endian JDWP header) into a byte buffer.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let total_len = u32::try_from(HEADER_SIZE + self.data.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(HEADER_SIZE + self.data.len());
        out.extend_from_slice(&total_len.to_be_bytes());
        out.extend_from_slice(&self.id.to_be_bytes());
        out.push(self.flags);
        out.push(self.command_set);
        out.push(self.command);
        out.extend_from_slice(&self.data);
        out
    }

    /// Decodes a raw JDWP packet byte buffer into a [`CommandPacket`].
    ///
    /// # Errors
    /// Returns an error if the buffer is shorter than [`HEADER_SIZE`] or is a reply packet.
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let Some(header) = raw.get(..HEADER_SIZE) else {
            return Err(InternalError("JDWP packet shorter than header".to_owned()));
        };
        let id_bytes: [u8; 4] = header
            .get(4..8)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| InternalError("Invalid JDWP command packet id".to_owned()))?;
        let id = u32::from_be_bytes(id_bytes);
        let flags = header.get(8).copied().unwrap_or(0);
        if (flags & FLAGS_REPLY) != 0 {
            return Err(InternalError(
                "Expected JDWP command packet, got reply".to_owned(),
            ));
        }
        let command_set = header.get(9).copied().unwrap_or(0);
        let command = header.get(10).copied().unwrap_or(0);
        let data = raw.get(HEADER_SIZE..).unwrap_or_default().to_vec();
        Ok(Self {
            id,
            flags,
            command_set,
            command,
            data,
        })
    }
}

/// Encoded JDWP reply packet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplyPacket {
    /// Matching command packet ID.
    pub id: u32,
    /// JDWP error code (`0` = `NONE`).
    pub error_code: u16,
    /// Reply payload bytes.
    pub data: Vec<u8>,
}

impl ReplyPacket {
    /// Creates a successful (`error_code = 0`) reply packet.
    #[must_use]
    pub fn ok(id: u32, data: Vec<u8>) -> Self {
        Self {
            id,
            error_code: error_code::NONE,
            data,
        }
    }

    /// Creates an error reply packet with empty payload.
    #[must_use]
    pub fn error(id: u32, code: u16) -> Self {
        Self {
            id,
            error_code: code,
            data: Vec::new(),
        }
    }

    /// Serializes this reply packet (with 11-byte big-endian JDWP header) into bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let total_len = u32::try_from(HEADER_SIZE + self.data.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(HEADER_SIZE + self.data.len());
        out.extend_from_slice(&total_len.to_be_bytes());
        out.extend_from_slice(&self.id.to_be_bytes());
        out.push(FLAGS_REPLY);
        out.extend_from_slice(&self.error_code.to_be_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    /// Decodes a complete raw JDWP reply packet (including its 11-byte header).
    ///
    /// # Errors
    /// Returns an error if the slice is truncated, declares a mismatched length, or does not have
    /// the JDWP reply flag (`0x80`) set.
    pub fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() < HEADER_SIZE {
            return Err(InternalError(format!(
                "Truncated JDWP reply packet ({} bytes)",
                raw.len()
            )));
        }
        let len_bytes: [u8; 4] = raw
            .get(0..4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| InternalError("Invalid JDWP reply length header".to_owned()))?;
        let declared_len = usize::try_from(u32::from_be_bytes(len_bytes))
            .map_err(|_| InternalError("Invalid JDWP reply length".to_owned()))?;
        if declared_len != raw.len() {
            return Err(InternalError(format!(
                "JDWP reply packet length mismatch: header={declared_len}, actual={}",
                raw.len()
            )));
        }
        let id_bytes: [u8; 4] = raw
            .get(4..8)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| InternalError("Invalid JDWP reply id".to_owned()))?;
        let flags = raw.get(8).copied().unwrap_or(0);
        if (flags & FLAGS_REPLY) == 0 {
            return Err(InternalError(format!(
                "Expected JDWP reply packet (flag 0x80), got flags=0x{flags:02x}"
            )));
        }
        let err_bytes: [u8; 2] = raw
            .get(9..11)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| InternalError("Invalid JDWP reply error code".to_owned()))?;
        Ok(Self {
            id: u32::from_be_bytes(id_bytes),
            error_code: u16::from_be_bytes(err_bytes),
            data: raw.get(HEADER_SIZE..).unwrap_or_default().to_vec(),
        })
    }
}

/// Big-endian cursor for reading JDWP packet payloads.
#[derive(Clone, Debug)]
pub struct PacketReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> PacketReader<'a> {
    /// Creates a new reader starting at offset 0.
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    /// Returns the number of unread bytes remaining.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or_else(|| InternalError("JDWP packet offset overflow".to_owned()))?;
        let slice = self
            .data
            .get(self.offset..end)
            .ok_or_else(|| InternalError("Unexpected EOF reading JDWP packet".to_owned()))?;
        self.offset = end;
        Ok(slice)
    }

    /// Reads an unsigned byte (`u8`).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_u8(&mut self) -> Result<u8> {
        let b = self.take(1)?;
        b.first()
            .copied()
            .ok_or_else(|| InternalError("Unexpected EOF reading JDWP packet".to_owned()))
    }

    /// Reads a signed byte (`i8`).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_i8(&mut self) -> Result<i8> {
        Ok(i8::from_be_bytes([self.read_u8()?]))
    }

    /// Reads a JDWP boolean byte (`0` = false, non-zero = true).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    /// Reads a big-endian `u16`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_u16(&mut self) -> Result<u16> {
        let arr: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading u16".to_owned()))?;
        Ok(u16::from_be_bytes(arr))
    }

    /// Reads a big-endian `i16`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_i16(&mut self) -> Result<i16> {
        let arr: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading i16".to_owned()))?;
        Ok(i16::from_be_bytes(arr))
    }

    /// Reads a big-endian `u32`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_u32(&mut self) -> Result<u32> {
        let arr: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading u32".to_owned()))?;
        Ok(u32::from_be_bytes(arr))
    }

    /// Reads a big-endian `i32`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_i32(&mut self) -> Result<i32> {
        let arr: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading i32".to_owned()))?;
        Ok(i32::from_be_bytes(arr))
    }

    /// Reads a big-endian `u64`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_u64(&mut self) -> Result<u64> {
        let arr: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading u64".to_owned()))?;
        Ok(u64::from_be_bytes(arr))
    }

    /// Reads a big-endian `i64`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_i64(&mut self) -> Result<i64> {
        let arr: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| InternalError("Unexpected EOF reading i64".to_owned()))?;
        Ok(i64::from_be_bytes(arr))
    }

    /// Reads a big-endian `f32`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    /// Reads a big-endian `f64`.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    /// Reads an 8-byte JDWP identifier (`objectID`, `referenceTypeID`, `methodID`, `fieldID`,
    /// `frameID`).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_id(&mut self) -> Result<u64> {
        self.read_u64()
    }

    /// Reads a length-prefixed UTF-8 JDWP string (`u32` byte length + bytes).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_string(&mut self) -> Result<String> {
        let len = usize::try_from(self.read_u32()?)
            .map_err(|_| InternalError("Invalid JDWP string length".to_owned()))?;
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Reads `len` raw bytes.
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        self.take(len)
    }

    /// Reads a JDWP `location` (`typeTag: u8, classID: u64, methodID: u64, index: u64`).
    ///
    /// # Errors
    /// Returns an error on unexpected end-of-packet.
    pub fn read_location(&mut self) -> Result<JdwpLocation> {
        let type_tag = self.read_u8()?;
        let class_id = self.read_id()?;
        let method_id = self.read_id()?;
        let index = self.read_u64()?;
        Ok(JdwpLocation {
            type_tag,
            class_id,
            method_id,
            index,
        })
    }
}

/// Big-endian builder for JDWP reply and event payloads.
#[derive(Clone, Debug, Default)]
pub struct PacketWriter {
    buf: Vec<u8>,
}

impl PacketWriter {
    /// Creates an empty [`PacketWriter`].
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Consumes this writer and returns the encoded payload bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Writes an unsigned byte (`u8`).
    pub fn write_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    /// Writes a signed byte (`i8`).
    pub fn write_i8(&mut self, value: i8) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a JDWP boolean (`1` = true, `0` = false).
    pub fn write_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    /// Writes a big-endian `u16`.
    pub fn write_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `i16`.
    pub fn write_i16(&mut self, value: i16) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `u32`.
    pub fn write_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `i32`.
    pub fn write_i32(&mut self, value: i32) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `u64`.
    pub fn write_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `i64`.
    pub fn write_i64(&mut self, value: i64) {
        self.buf.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes a big-endian `f32`.
    pub fn write_f32(&mut self, value: f32) {
        self.write_u32(value.to_bits());
    }

    /// Writes a big-endian `f64`.
    pub fn write_f64(&mut self, value: f64) {
        self.write_u64(value.to_bits());
    }

    /// Writes an 8-byte JDWP identifier.
    pub fn write_id(&mut self, id: u64) {
        self.write_u64(id);
    }

    /// Writes a length-prefixed UTF-8 JDWP string (`u32` byte length + bytes).
    pub fn write_string(&mut self, text: &str) {
        let bytes = text.as_bytes();
        self.write_u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.buf.extend_from_slice(bytes);
    }

    /// Writes raw bytes directly without a length prefix.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Writes a JDWP `location` (`typeTag: u8, classID: u64, methodID: u64, index: u64`).
    pub fn write_location(&mut self, loc: &JdwpLocation) {
        self.write_u8(loc.type_tag);
        self.write_id(loc.class_id);
        self.write_id(loc.method_id);
        self.write_u64(loc.index);
    }

    /// Writes a JDWP `tagged-objectID` (`tag: u8, objectID: u64`).
    pub fn write_tagged_object_id(&mut self, object_tag: u8, object_id: u64) {
        self.write_u8(object_tag);
        self.write_id(object_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_packet_codec_roundtrip() -> Result<()> {
        let mut writer = PacketWriter::new();
        writer.write_bool(true);
        writer.write_i8(-5);
        writer.write_i16(-300);
        writer.write_i32(42);
        writer.write_i64(0x0102_0304_0506_0708);
        writer.write_f32(1.5);
        writer.write_f64(2.25);
        writer.write_string("hello jdwp");
        let loc = JdwpLocation {
            type_tag: type_tag::CLASS,
            class_id: 100,
            method_id: 200,
            index: 12,
        };
        writer.write_location(&loc);

        let cmd = CommandPacket {
            id: 7,
            flags: FLAGS_NONE,
            command_set: command_set::VIRTUAL_MACHINE,
            command: 1,
            data: writer.into_bytes(),
        };
        let encoded = cmd.encode();
        let decoded = CommandPacket::decode(&encoded)?;
        assert_eq!(decoded, cmd);

        let mut reader = PacketReader::new(&decoded.data);
        assert!(reader.read_bool()?);
        assert_eq!(reader.read_i8()?, -5);
        assert_eq!(reader.read_i16()?, -300);
        assert_eq!(reader.read_i32()?, 42);
        assert_eq!(reader.read_i64()?, 0x0102_0304_0506_0708);
        assert!((reader.read_f32()? - 1.5).abs() < f32::EPSILON);
        assert!((reader.read_f64()? - 2.25).abs() < f64::EPSILON);
        assert_eq!(reader.read_string()?, "hello jdwp");
        assert_eq!(reader.read_location()?, loc);
        assert_eq!(reader.remaining(), 0);

        let reply = ReplyPacket::ok(7, vec![1, 2, 3]);
        let reply_bytes = reply.encode();
        assert_eq!(reply_bytes.len(), HEADER_SIZE + 3);
        assert_eq!(reply_bytes.get(8).copied(), Some(FLAGS_REPLY));
        assert_eq!(ReplyPacket::decode(&reply_bytes)?, reply);

        let err_reply = ReplyPacket::error(9, error_code::INVALID_OBJECT);
        assert_eq!(ReplyPacket::decode(&err_reply.encode())?, err_reply);

        // Decode error paths for CommandPacket and ReplyPacket.
        assert!(CommandPacket::decode(&[0u8; 4]).is_err());
        assert!(CommandPacket::decode(&reply_bytes).is_err());
        assert!(ReplyPacket::decode(&[0u8; 4]).is_err());
        assert!(ReplyPacket::decode(&encoded).is_err());
        let mut bad_len = reply_bytes;
        if let Some(first_four) = bad_len.get_mut(0..4) {
            first_four.copy_from_slice(&99u32.to_be_bytes());
        }
        assert!(ReplyPacket::decode(&bad_len).is_err());

        // PacketReader EOF and overflow errors.
        let mut eof_reader = PacketReader::new(&[]);
        assert!(eof_reader.read_u8().is_err());
        assert!(eof_reader.read_u16().is_err());
        assert!(eof_reader.read_i16().is_err());
        assert!(eof_reader.read_u32().is_err());
        assert!(eof_reader.read_i32().is_err());
        assert!(eof_reader.read_u64().is_err());
        assert!(eof_reader.read_i64().is_err());
        assert!(eof_reader.read_bytes(usize::MAX).is_err());
        assert!(eof_reader.read_string().is_err());
        Ok(())
    }
}
