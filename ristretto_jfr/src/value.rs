//! Typed JFR event and struct field values.

use indexmap::IndexMap;

/// A structured JFR value (such as `java.lang.Thread`, `java.lang.Class`, `jdk.types.Method`,
/// `jdk.types.StackTrace`, or a custom struct type).
#[derive(Clone, Debug, PartialEq)]
pub struct StructValue {
    /// Fully-qualified JFR type name (for example, `"java.lang.Thread"`).
    pub type_name: String,
    /// Ordered map of field names to decoded values.
    pub fields: IndexMap<String, Value>,
}

impl StructValue {
    /// Creates an empty struct value for `type_name`.
    #[must_use]
    pub fn new(type_name: impl Into<String>) -> Self {
        Self {
            type_name: type_name.into(),
            fields: IndexMap::new(),
        }
    }

    /// Returns the value of field `name`, if present.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    /// Returns field `name` as a string slice if it is [`Value::String`].
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.fields.get(name).and_then(Value::as_str)
    }

    /// Returns field `name` as an `i64` if it is an integer primitive.
    #[must_use]
    pub fn get_i64(&self, name: &str) -> Option<i64> {
        self.fields.get(name).and_then(Value::as_i64)
    }

    /// Returns field `name` as a `bool` if it is [`Value::Boolean`].
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.fields.get(name).and_then(Value::as_bool)
    }

    /// Returns field `name` as a nested [`StructValue`] if it is [`Value::Struct`].
    #[must_use]
    pub fn get_struct(&self, name: &str) -> Option<&Self> {
        self.fields.get(name).and_then(Value::as_struct)
    }

    /// Returns field `name` as an array slice if it is [`Value::Array`].
    #[must_use]
    pub fn get_array(&self, name: &str) -> Option<&[Value]> {
        self.fields.get(name).and_then(Value::as_array)
    }
}

/// A dynamically typed field value decoded from a JFR recording.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Null reference (null string or constant-pool ID `0`).
    Null,
    /// Java `boolean`.
    Boolean(bool),
    /// Java `byte`.
    Byte(i8),
    /// Java `char` (UTF-16 code unit).
    Char(u16),
    /// Java `short`.
    Short(i16),
    /// Java `int`.
    Int(i32),
    /// Java `long`.
    Long(i64),
    /// Java `float`.
    Float(f32),
    /// Java `double`.
    Double(f64),
    /// Java `java.lang.String` (or unwrapped simple-type string such as `jdk.types.Symbol`).
    String(String),
    /// Structured JFR object value.
    Struct(StructValue),
    /// One- or multi-dimensional array value.
    Array(Vec<Self>),
}

impl Value {
    /// Returns `true` if this value is [`Value::Null`].
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns the inner string slice if this value is [`Value::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the inner boolean if this value is [`Value::Boolean`].
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns the integer value widened to `i64`, if this value is an integral primitive.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Byte(v) => Some(i64::from(*v)),
            Self::Char(v) => Some(i64::from(*v)),
            Self::Short(v) => Some(i64::from(*v)),
            Self::Int(v) => Some(i64::from(*v)),
            Self::Long(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the numeric value widened to `f64`, if this value is numeric.
    #[must_use]
    #[expect(clippy::cast_precision_loss)]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Byte(v) => Some(f64::from(*v)),
            Self::Char(v) => Some(f64::from(*v)),
            Self::Short(v) => Some(f64::from(*v)),
            Self::Int(v) => Some(f64::from(*v)),
            Self::Long(v) => Some(*v as f64),
            Self::Float(v) => Some(f64::from(*v)),
            Self::Double(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the inner [`StructValue`] if this value is [`Value::Struct`].
    #[must_use]
    pub fn as_struct(&self) -> Option<&StructValue> {
        match self {
            Self::Struct(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Value::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}
