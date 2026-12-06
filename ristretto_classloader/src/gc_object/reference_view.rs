//! Typed read and mutable reference projections (`FlatReference`, `FlatReferenceMut`).

use super::{FlatObjectArray, FlatObjectView};
use crate::Error::InvalidValueType;
use crate::{Class, Result, Value};
use ahash::AHashSet;
use ristretto_gc::ObjectHeader;
use std::fmt::{self, Debug, Display};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Zero-lock classified read view over any flat Immix Java object or array.
pub enum FlatReference<'a> {
    BooleanArray(&'a [i8]),
    ByteArray(&'a [i8]),
    CharArray(&'a [u16]),
    ShortArray(&'a [i16]),
    IntArray(&'a [i32]),
    LongArray(&'a [i64]),
    FloatArray(&'a [f32]),
    DoubleArray(&'a [f64]),
    Array(FlatObjectArray<'a>),
    Object(FlatObjectView<'a>),
}

impl FlatReference<'_> {
    /// Returns the JVM class name of this reference.
    ///
    /// # Errors
    /// Never fails on valid flat objects.
    pub fn class_name(&self) -> Result<String> {
        Ok(match self {
            Self::BooleanArray(_) => "[Z".to_owned(),
            Self::ByteArray(_) => "[B".to_owned(),
            Self::CharArray(_) => "[C".to_owned(),
            Self::ShortArray(_) => "[S".to_owned(),
            Self::IntArray(_) => "[I".to_owned(),
            Self::LongArray(_) => "[J".to_owned(),
            Self::FloatArray(_) => "[F".to_owned(),
            Self::DoubleArray(_) => "[D".to_owned(),
            Self::Array(array) => array.class.name().to_owned(),
            Self::Object(object) => object.class.name().to_owned(),
        })
    }

    /// Returns a slice of `boolean[]` elements (stored as `i8`).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a boolean array.
    pub fn as_bool_vec_ref(&self) -> Result<&[i8]> {
        match self {
            Self::BooleanArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected boolean array".to_owned())),
        }
    }

    /// Returns a slice of `byte[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a byte array.
    pub fn as_byte_vec_ref(&self) -> Result<&[i8]> {
        match self {
            Self::ByteArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected byte array".to_owned())),
        }
    }

    /// Returns a slice of `char[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a char array.
    pub fn as_char_vec_ref(&self) -> Result<&[u16]> {
        match self {
            Self::CharArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected char array".to_owned())),
        }
    }

    /// Returns a slice of `short[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a short array.
    pub fn as_short_vec_ref(&self) -> Result<&[i16]> {
        match self {
            Self::ShortArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected short array".to_owned())),
        }
    }

    /// Returns a slice of `int[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an int array.
    pub fn as_int_vec_ref(&self) -> Result<&[i32]> {
        match self {
            Self::IntArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected int array".to_owned())),
        }
    }

    /// Returns a slice of `long[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a long array.
    pub fn as_long_vec_ref(&self) -> Result<&[i64]> {
        match self {
            Self::LongArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected long array".to_owned())),
        }
    }

    /// Returns a slice of `float[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a float array.
    pub fn as_float_vec_ref(&self) -> Result<&[f32]> {
        match self {
            Self::FloatArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected float array".to_owned())),
        }
    }

    /// Returns a slice of `double[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a double array.
    pub fn as_double_vec_ref(&self) -> Result<&[f64]> {
        match self {
            Self::DoubleArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected double array".to_owned())),
        }
    }

    /// Returns a raw byte view over any primitive array.
    #[must_use]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => Some(bytemuck::cast_slice(a)),
            Self::CharArray(a) => Some(bytemuck::cast_slice(a)),
            Self::ShortArray(a) => Some(bytemuck::cast_slice(a)),
            Self::IntArray(a) => Some(bytemuck::cast_slice(a)),
            Self::LongArray(a) => Some(bytemuck::cast_slice(a)),
            Self::FloatArray(a) => Some(bytemuck::cast_slice(a)),
            Self::DoubleArray(a) => Some(bytemuck::cast_slice(a)),
            Self::Array(_) | Self::Object(_) => None,
        }
    }

    /// Returns the `FlatObjectView` if this is a Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_ref(&self) -> Result<&FlatObjectView<'_>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns `(class, elements)` for a reference array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a reference array.
    pub fn as_class_vec_ref(&self) -> Result<(Arc<Class>, Vec<Value>)> {
        match self {
            Self::Array(array) => Ok((Arc::clone(&array.class), array.to_vec())),
            _ => Err(InvalidValueType("Expected reference array".to_owned())),
        }
    }

    /// Address-based hash code.
    #[must_use]
    pub fn hash_code(&self) -> usize {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => a.as_ptr() as usize,
            Self::CharArray(a) => a.as_ptr() as usize,
            Self::ShortArray(a) => a.as_ptr() as usize,
            Self::IntArray(a) => a.as_ptr() as usize,
            Self::LongArray(a) => a.as_ptr() as usize,
            Self::FloatArray(a) => a.as_ptr() as usize,
            Self::DoubleArray(a) => a.as_ptr() as usize,
            Self::Array(a) => a.header as usize,
            Self::Object(o) => o.header as usize,
        }
    }

    /// Unboxes `java/lang/Boolean`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Boolean`.
    pub fn as_bool(&self) -> Result<bool> {
        self.as_object_ref()?.as_bool()
    }

    /// Unboxes `java/lang/Character`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Character`.
    pub fn as_char(&self) -> Result<char> {
        self.as_object_ref()?.as_char()
    }

    /// Unboxes `java/lang/Byte`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_i8(&self) -> Result<i8> {
        self.as_object_ref()?.as_i8()
    }

    /// Unboxes `java/lang/Byte` as `u8`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_u8(&self) -> Result<u8> {
        self.as_object_ref()?.as_u8()
    }

    /// Unboxes `java/lang/Short`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_i16(&self) -> Result<i16> {
        self.as_object_ref()?.as_i16()
    }

    /// Unboxes `java/lang/Short` as `u16`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_u16(&self) -> Result<u16> {
        self.as_object_ref()?.as_u16()
    }

    /// Unboxes `java/lang/Integer`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_i32(&self) -> Result<i32> {
        self.as_object_ref()?.as_i32()
    }

    /// Unboxes `java/lang/Integer` as `u32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_u32(&self) -> Result<u32> {
        self.as_object_ref()?.as_u32()
    }

    /// Unboxes `java/lang/Long`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_i64(&self) -> Result<i64> {
        self.as_object_ref()?.as_i64()
    }

    /// Unboxes `java/lang/Long` as `u64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_u64(&self) -> Result<u64> {
        self.as_object_ref()?.as_u64()
    }

    /// Unboxes `java/lang/Long` as `isize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_isize(&self) -> Result<isize> {
        self.as_object_ref()?.as_isize()
    }

    /// Unboxes `java/lang/Long` as `usize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_usize(&self) -> Result<usize> {
        self.as_object_ref()?.as_usize()
    }

    /// Unboxes `java/lang/Float`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Float`.
    pub fn as_f32(&self) -> Result<f32> {
        self.as_object_ref()?.as_f32()
    }

    /// Unboxes `java/lang/Double`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Double`.
    pub fn as_f64(&self) -> Result<f64> {
        self.as_object_ref()?.as_f64()
    }

    /// Extracts a Rust `String` from a `java/lang/String`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/String`.
    pub fn as_string(&self) -> Result<String> {
        self.as_object_ref()?.as_string()
    }
}

impl Debug for FlatReference<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BooleanArray(a) => write!(f, "BooleanArray({a:?})"),
            Self::ByteArray(a) => write!(f, "ByteArray({a:?})"),
            Self::CharArray(a) => write!(f, "CharArray({a:?})"),
            Self::ShortArray(a) => write!(f, "ShortArray({a:?})"),
            Self::IntArray(a) => write!(f, "IntArray({a:?})"),
            Self::LongArray(a) => write!(f, "LongArray({a:?})"),
            Self::FloatArray(a) => write!(f, "FloatArray({a:?})"),
            Self::DoubleArray(a) => write!(f, "DoubleArray({a:?})"),
            Self::Array(a) => Debug::fmt(a, f),
            Self::Object(o) => Debug::fmt(o, f),
        }
    }
}

impl Display for FlatReference<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn fmt_vec<T: Debug>(f: &mut fmt::Formatter<'_>, name: &str, slice: &[T]) -> fmt::Result {
            let mut values = Vec::with_capacity(slice.len().min(64));
            for value in slice {
                let mut text = format!("{value:?}");
                if text.len() > 100 {
                    text.truncate(97);
                    text.push_str("...");
                }
                values.push(text);
            }
            write!(f, "{name}[{}]", values.join(", "))
        }
        match self {
            Self::BooleanArray(a) => fmt_vec(f, "boolean", a),
            Self::ByteArray(a) => fmt_vec(f, "byte", a),
            Self::CharArray(a) => fmt_vec(f, "char", a),
            Self::ShortArray(a) => fmt_vec(f, "short", a),
            Self::IntArray(a) => fmt_vec(f, "int", a),
            Self::LongArray(a) => fmt_vec(f, "long", a),
            Self::FloatArray(a) => fmt_vec(f, "float", a),
            Self::DoubleArray(a) => fmt_vec(f, "double", a),
            Self::Array(a) => write!(f, "{}[{}]", a.class.array_component_type(), a.len),
            Self::Object(o) => Display::fmt(o, f),
        }
    }
}

impl Hash for FlatReference<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::BooleanArray(a) => {
                0u8.hash(state);
                a.hash(state);
            }
            Self::ByteArray(a) => {
                1u8.hash(state);
                a.hash(state);
            }
            Self::CharArray(a) => {
                2u8.hash(state);
                a.hash(state);
            }
            Self::ShortArray(a) => {
                3u8.hash(state);
                a.hash(state);
            }
            Self::IntArray(a) => {
                4u8.hash(state);
                a.hash(state);
            }
            Self::LongArray(a) => {
                5u8.hash(state);
                a.hash(state);
            }
            Self::FloatArray(a) => {
                6u8.hash(state);
                for v in *a {
                    v.to_bits().hash(state);
                }
            }
            Self::DoubleArray(a) => {
                7u8.hash(state);
                for v in *a {
                    v.to_bits().hash(state);
                }
            }
            Self::Array(a) => {
                8u8.hash(state);
                a.class.name().hash(state);
                a.len.hash(state);
                for v in a.to_vec() {
                    v.hash(state);
                }
            }
            Self::Object(o) => {
                9u8.hash(state);
                o.hash(state);
            }
        }
    }
}

/// Zero-lock classified mutable view over any flat Immix Java object or array.
#[derive(Debug)]
pub enum FlatReferenceMut<'a> {
    BooleanArray(&'a mut [i8]),
    ByteArray(&'a mut [i8]),
    CharArray(&'a mut [u16]),
    ShortArray(&'a mut [i16]),
    IntArray(&'a mut [i32]),
    LongArray(&'a mut [i64]),
    FloatArray(&'a mut [f32]),
    DoubleArray(&'a mut [f64]),
    Array(FlatObjectArray<'a>),
    Object(FlatObjectView<'a>),
}

impl<'a> FlatReferenceMut<'a> {
    /// Returns a mutable raw byte view over any primitive array.
    #[must_use]
    pub fn as_bytes_mut(&mut self) -> Option<&mut [u8]> {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::CharArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::ShortArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::IntArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::LongArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::FloatArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::DoubleArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::Array(_) | Self::Object(_) => None,
        }
    }

    /// Returns a mutable reference to `FlatObjectView` if this is a class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_mut(&mut self) -> Result<&mut FlatObjectView<'a>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns a read-only reference to `FlatObjectView` if this is a class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_ref(&self) -> Result<&FlatObjectView<'a>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns a mutable slice of `byte[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a byte array.
    pub fn as_byte_vec_mut(&mut self) -> Result<&mut [i8]> {
        match self {
            Self::ByteArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected byte array".to_owned())),
        }
    }

    /// Returns a mutable slice of `float[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a float array.
    pub fn as_float_vec_mut(&mut self) -> Result<&mut [f32]> {
        match self {
            Self::FloatArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected float array".to_owned())),
        }
    }

    /// Returns a mutable slice of `double[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a double array.
    pub fn as_double_vec_mut(&mut self) -> Result<&mut [f64]> {
        match self {
            Self::DoubleArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected double array".to_owned())),
        }
    }

    /// Sets element `index` of a flat reference array with SATB + card barrier.
    ///
    /// # Errors
    /// Returns an error if this is not a reference array, `index` is out of bounds, or `value` is not an object.
    pub fn set_array_element(&mut self, index: usize, value: Value) -> Result<()> {
        match self {
            Self::Array(array) => array.set(index, value),
            _ => Err(InvalidValueType("Expected reference array".to_owned())),
        }
    }
}

/// Structural value equality handling cycles cleanly for `PartialEq for Value`.
pub(crate) fn values_equal_with_visited(
    a: &Value,
    b: &Value,
    visited: &mut AHashSet<(*mut ObjectHeader, *mut ObjectHeader)>,
) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Long(x), Value::Long(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Double(x), Value::Double(y)) => x.to_bits() == y.to_bits(),
        (Value::Object(None), Value::Object(None)) | (Value::Unused, Value::Unused) => true,
        (Value::Object(Some(x)), Value::Object(Some(y))) => {
            if x.ptr_eq(y) {
                return true;
            }
            let (Ok(rx), Ok(ry)) = (x.as_reference(), y.as_reference()) else {
                return false;
            };
            match (rx, ry) {
                (FlatReference::BooleanArray(a), FlatReference::BooleanArray(b))
                | (FlatReference::ByteArray(a), FlatReference::ByteArray(b)) => a == b,
                (FlatReference::CharArray(a), FlatReference::CharArray(b)) => a == b,
                (FlatReference::ShortArray(a), FlatReference::ShortArray(b)) => a == b,
                (FlatReference::IntArray(a), FlatReference::IntArray(b)) => a == b,
                (FlatReference::LongArray(a), FlatReference::LongArray(b)) => a == b,
                (FlatReference::FloatArray(a), FlatReference::FloatArray(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(x, y)| x.to_bits() == y.to_bits())
                }
                (FlatReference::DoubleArray(a), FlatReference::DoubleArray(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(x, y)| x.to_bits() == y.to_bits())
                }
                (FlatReference::Array(a), FlatReference::Array(b)) => {
                    if a.len != b.len || a.class.name() != b.class.name() {
                        return false;
                    }
                    if !visited.insert((a.header, b.header)) {
                        return true;
                    }
                    a.to_vec()
                        .iter()
                        .zip(b.to_vec().iter())
                        .all(|(x, y)| values_equal_with_visited(x, y, visited))
                }
                (FlatReference::Object(a), FlatReference::Object(b)) => {
                    a.equal_with_visited(&b, visited)
                }
                _ => false,
            }
        }
        _ => false,
    }
}
