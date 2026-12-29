//! Java Debug Wire Protocol (JDWP) binary codec, constants, and JNI signature utilities.
//!
//! This module is target-independent and compiles cleanly on native platforms as well as
//! `wasm32-wasip3`.

mod codec;
mod constants;
mod event;
mod signature;
mod value;

pub use codec::{PacketReader, PacketWriter};
pub use constants::{
    ClassStatus, CommandSet, ErrorCode, EventKind, InvokeOptions, StepDepth, StepSize,
    SuspendPolicy, Tag, ThreadStatus, TypeTag,
};
pub use event::{CompositeEvent, Event, EventModifier};
pub use signature::{
    class_name_to_signature, class_pattern_matches, parse_method_param_tags,
    parse_method_signature, signature_to_type_name,
};
pub use value::{IdSizes, Location, TaggedObjectId, TaggedValue, UntaggedValue};

use crate::error::{Error, Result};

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
    #[expect(
        clippy::too_many_lines,
        reason = "wire layouts for the event variants are compared side by side"
    )]
    fn lifecycle_watchpoint_and_monitor_events_use_negotiated_id_sizes() {
        let sizes = IdSizes {
            field_id_size: 4,
            method_id_size: 2,
            object_id_size: 4,
            reference_type_id_size: 8,
            frame_id_size: 8,
        };
        let request_id = 7;
        let thread = 0x1020_3040;
        let location = Location {
            type_tag: TypeTag::Interface,
            class_id: 0x0102_0304_0506_0708,
            method_id: 0x090a,
            index: 11,
        };
        let object = TaggedObjectId {
            tag: Tag::Object,
            object_id: 0xa1b2_c3d4,
        };
        let location_bytes: &[u8] = &[2, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0, 0, 0, 0, 0, 0, 11];
        let object_bytes: &[u8] = &[b'L', 0xa1, 0xb2, 0xc3, 0xd4];
        let thread_bytes: &[u8] = &[0x10, 0x20, 0x30, 0x40];
        for (event, kind, fields) in [
            (
                Event::ThreadStart { request_id, thread },
                6,
                vec![thread_bytes],
            ),
            (
                Event::ThreadDeath { request_id, thread },
                7,
                vec![thread_bytes],
            ),
            (
                Event::ClassUnload {
                    request_id,
                    signature: "LP;".into(),
                },
                9,
                vec![&[0, 0, 0, 3, b'L', b'P', b';']],
            ),
            (
                Event::FieldAccess {
                    request_id,
                    thread,
                    location,
                    ref_type_tag: TypeTag::Class,
                    type_id: 12,
                    field_id: 0x1234_5678,
                    object,
                },
                20,
                vec![
                    thread_bytes,
                    location_bytes,
                    &[1, 0, 0, 0, 0, 0, 0, 0, 12],
                    &[0x12, 0x34, 0x56, 0x78],
                    object_bytes,
                ],
            ),
            (
                Event::MethodEntry {
                    request_id,
                    thread,
                    location,
                },
                40,
                vec![thread_bytes, location_bytes],
            ),
            (
                Event::MethodExit {
                    request_id,
                    thread,
                    location,
                },
                41,
                vec![thread_bytes, location_bytes],
            ),
            (
                Event::MonitorContendedEnter {
                    request_id,
                    thread,
                    object,
                    location,
                },
                43,
                vec![thread_bytes, object_bytes, location_bytes],
            ),
            (
                Event::MonitorContendedEntered {
                    request_id,
                    thread,
                    object,
                    location,
                },
                44,
                vec![thread_bytes, object_bytes, location_bytes],
            ),
            (
                Event::MonitorWait {
                    request_id,
                    thread,
                    object,
                    location,
                    timeout: 257,
                },
                45,
                vec![
                    thread_bytes,
                    object_bytes,
                    location_bytes,
                    &[0, 0, 0, 0, 0, 0, 1, 1],
                ],
            ),
            (
                Event::MonitorWaited {
                    request_id,
                    thread,
                    object,
                    location,
                    timed_out: true,
                },
                46,
                vec![thread_bytes, object_bytes, location_bytes, &[1]],
            ),
        ] {
            assert_eq!(event.kind().as_u8(), kind);
            assert_eq!(event.request_id(), request_id);
            assert_eq!(event.thread_id(), (kind != 9).then_some(thread));
            let mut wire = vec![1, 0, 0, 0, 1, kind, 0, 0, 0, 7];
            for field in fields {
                wire.extend_from_slice(field);
            }
            let composite = CompositeEvent {
                suspend_policy: SuspendPolicy::EventThread,
                events: vec![event],
            };
            let mut writer = PacketWriter::new(sizes);
            writer.write_composite_event(&composite).unwrap();
            assert_eq!(writer.into_bytes(), wire);
            let mut reader = PacketReader::new(&wire, sizes);
            assert_eq!(reader.read_composite_event().unwrap(), composite);
            assert_eq!(reader.remaining(), 0);
        }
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

    #[test]
    fn test_packet_reader_rejects_oversized_counts_and_void_arrays() {
        let sizes = IdSizes::default();

        // Array region with Void element tag and huge count must fail cleanly (no infinite loop/OOM).
        let void_arr = [Tag::Void.as_u8(), 0x7F, 0xFF, 0xFF, 0xFF];
        let mut r = PacketReader::new(&void_arr, sizes);
        assert!(r.read_array_region().is_err());

        // Array region with huge count in truncated payload must return EOF without OOM.
        let huge_arr = [Tag::Byte.as_u8(), 0x7F, 0xFF, 0xFF, 0xFF];
        let mut r = PacketReader::new(&huge_arr, sizes);
        assert!(r.read_array_region().is_err());

        // Composite event with huge count in truncated payload must return EOF without OOM.
        let huge_ev = [SuspendPolicy::All.as_u8(), 0x7F, 0xFF, 0xFF, 0xFF];
        let mut r = PacketReader::new(&huge_ev, sizes);
        assert!(r.read_composite_event().is_err());
    }

    #[test]
    fn test_constants_and_signatures_edge_cases() {
        let reply = Packet::Reply(ReplyPacket::ok(77, vec![1, 2]));
        assert_eq!(reply.id(), 77);
        let oversized = Packet::Command(CommandPacket::new(
            1,
            CommandSet::VirtualMachine,
            1,
            vec![0u8; MAX_PACKET_LEN],
        ));
        assert!(oversized.encode().is_err());

        assert!(Tag::from_u8(0xFF).is_err());
        assert_eq!(Tag::from_signature(""), None);
        assert_eq!(Tag::from_signature("X"), None);
        for (sig, expected) in [
            ("B", Tag::Byte),
            ("C", Tag::Char),
            ("D", Tag::Double),
            ("F", Tag::Float),
            ("I", Tag::Int),
            ("J", Tag::Long),
            ("S", Tag::Short),
            ("Z", Tag::Boolean),
            ("V", Tag::Void),
            ("[I", Tag::Array),
            ("Ljava/lang/Object;", Tag::Object),
        ] {
            assert_eq!(Tag::from_signature(sig), Some(expected));
        }
        assert!(Tag::Int.is_primitive());
        assert!(Tag::Byte.is_primitive());
        assert!(Tag::Boolean.is_primitive());
        assert!(!Tag::Object.is_primitive());
        assert!(!Tag::Void.is_primitive());

        assert_eq!(TypeTag::from_u8(3).expect("array"), TypeTag::Array);
        assert!(TypeTag::from_u8(99).is_err());

        for (raw, kind) in [
            (3, EventKind::FramePop),
            (5, EventKind::UserDefined),
            (10, EventKind::ClassLoad),
            (30, EventKind::ExceptionCatch),
            (100, EventKind::VmDisconnected),
        ] {
            assert_eq!(EventKind::from_u8(raw).expect("kind"), kind);
            assert_eq!(kind.as_u8(), raw);
        }
        assert!(EventKind::from_u8(255).is_err());

        assert_eq!(
            SuspendPolicy::from_u8(0).expect("none"),
            SuspendPolicy::None
        );
        assert!(SuspendPolicy::from_u8(9).is_err());

        let combined = InvokeOptions::SINGLE_THREADED.union(InvokeOptions::NONVIRTUAL);
        assert_eq!(combined.bits(), 0x03);

        let all_status = ClassStatus(
            ClassStatus::VERIFIED
                | ClassStatus::PREPARED
                | ClassStatus::INITIALIZED
                | ClassStatus::ERROR,
        );
        assert!(all_status.is_verified());
        assert!(all_status.is_prepared());
        assert!(all_status.is_initialized());
        assert!(all_status.is_error());
        assert!(!ClassStatus(0).is_verified());
        assert!(!ClassStatus(0).is_initialized());
        assert!(!ClassStatus(0).is_error());

        for (raw, status, text) in [
            (0, ThreadStatus::Zombie, "zombie"),
            (1, ThreadStatus::Running, "running"),
            (2, ThreadStatus::Sleeping, "sleeping"),
            (3, ThreadStatus::Monitor, "cond. waiting"),
            (4, ThreadStatus::Wait, "waiting in a monitor"),
        ] {
            assert_eq!(ThreadStatus::from_i32(raw).expect("status"), status);
            assert_eq!(status.as_i32(), raw);
            assert_eq!(status.to_string(), text);
        }
        assert!(ThreadStatus::from_i32(99).is_err());
    }

    #[test]
    fn test_signatures_values_and_codec_edge_cases() {
        assert_eq!(class_name_to_signature(""), "");
        assert_eq!(class_name_to_signature("   "), "");
        for (java_ty, jni_sig) in [
            ("boolean", "Z"),
            ("byte", "B"),
            ("char", "C"),
            ("short", "S"),
            ("int", "I"),
            ("long", "J"),
            ("float", "F"),
            ("double", "D"),
            ("void", "V"),
            ("[I", "[I"),
            ("Ljava/lang/String;", "Ljava/lang/String;"),
        ] {
            assert_eq!(class_name_to_signature(java_ty), jni_sig);
        }
        assert_eq!(signature_to_type_name("B"), "byte");
        assert_eq!(signature_to_type_name("C"), "char");
        assert_eq!(signature_to_type_name("D"), "double");
        assert_eq!(signature_to_type_name("F"), "float");
        assert_eq!(signature_to_type_name("S"), "short");
        assert_eq!(signature_to_type_name("Z"), "boolean");
        assert_eq!(signature_to_type_name("J"), "long");
        assert_eq!(signature_to_type_name("raw"), "raw");
        assert!(parse_method_signature("no_parens").is_none());
        assert!(parse_method_signature("(I").is_none());
        assert!(parse_method_signature("(Ljava/lang/String)V").is_none());
        assert!(parse_method_param_tags("no_parens").is_none());
        assert!(parse_method_param_tags("(X)V").is_none());
        assert!(parse_method_param_tags("()X").is_none());
        assert!(class_pattern_matches("Main", "Main"));
        assert!(!class_pattern_matches("Main", "Other"));

        assert!(TaggedValue::Object(0).is_null());
        assert!(TaggedValue::String(0).is_null());
        assert!(!TaggedValue::Object(1).is_null());
        assert!(!TaggedValue::Int(0).is_null());

        let sizes = IdSizes::default();
        let mut w = PacketWriter::new(sizes);
        w.write_u8(1);
        assert_eq!(w.as_bytes(), &[1]);
        assert!(w.write_count(usize::MAX).is_err());
        assert!(w.write_id(1, 0).is_err());
        assert!(w.write_id(1, 9).is_err());

        let mut r = PacketReader::new(&[1, 2], sizes);
        assert_eq!(r.id_sizes(), sizes);
        assert_eq!(r.read_u8().expect("u8"), 1);
        assert!(r.read_bytes(usize::MAX).is_err());
        assert!(r.read_id(0).is_err());
        assert!(r.read_id(9).is_err());

        let bad_utf8 = [0, 0, 0, 2, 0xFF, 0xFE];
        let mut r = PacketReader::new(&bad_utf8, sizes);
        assert!(r.read_string().is_err());

        let neg_count = (-1i32).to_be_bytes();
        let mut r = PacketReader::new(&neg_count, sizes);
        assert!(r.read_count().is_err());

        let unsupported_ev = [
            SuspendPolicy::All.as_u8(),
            0,
            0,
            0,
            1,
            EventKind::FramePop.as_u8(),
            0,
            0,
            0,
            7,
        ];
        let mut r = PacketReader::new(&unsupported_ev, sizes);
        assert!(r.read_composite_event().is_err());
    }
}
