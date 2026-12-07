//! Big-endian JDWP wire payload decoder ([`PacketReader`]) and encoder ([`PacketWriter`]).

use super::constants::{ClassStatus, EventKind, SuspendPolicy, Tag, TypeTag};
use super::event::{CompositeEvent, Event, EventModifier};
use super::value::{IdSizes, Location, TaggedObjectId, TaggedValue, UntaggedValue};
use crate::error::{Error, Result};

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
        if element_tag == Tag::Void {
            return Err(Error::Protocol(
                "void is not a valid JDWP array element tag".to_string(),
            ));
        }
        let count = self.read_count()?;
        let mut values = Vec::with_capacity(count.min(self.remaining()));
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
        let mut events = Vec::with_capacity(count.min(self.remaining() / 5));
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
