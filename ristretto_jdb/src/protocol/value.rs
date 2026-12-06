//! JDWP identifier sizes, bytecode locations, and tagged/untagged runtime value types.

use super::constants::{Tag, TypeTag};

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
