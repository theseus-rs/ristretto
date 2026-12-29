use crate::Error::InvalidValueType;
use crate::gc_object::GcObject;
use crate::{Class, FlatReference, Object, Result, Value};
use ristretto_gc::{
    GarbageCollector, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY,
    TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY,
    TYPE_ID_SHORT_ARRAY,
};
use std::fmt::{self, Debug, Display};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use zerocopy::transmute_ref;

/// Represents an object array builder payload prior to publication into flat Immix storage.
#[derive(Clone, Debug)]
pub struct ObjectArray {
    pub class: Arc<Class>,
    pub elements: Vec<Value>,
}

impl Eq for ObjectArray {}

impl PartialEq for ObjectArray {
    fn eq(&self, other: &Self) -> bool {
        self.class == other.class && self.elements == other.elements
    }
}

/// Builder / transfer enum for constructing flat Immix-backed Java objects and arrays.
///
/// Live heap references inside [`Value::Object`] are always stored directly as flat
/// [`GcObject`] handles in Immix memory; [`Reference::Flat`] moves an already-allocated
/// [`GcObject`] into [`Value`] with zero copying.
#[derive(Clone, Debug)]
pub enum Reference {
    /// Already allocated directly in flat Immix storage (zero-copy move into `Value`).
    Flat(GcObject),
    BooleanArray(Vec<i8>),
    ByteArray(Vec<i8>),
    CharArray(Vec<u16>),
    ShortArray(Vec<i16>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
    FloatArray(Vec<f32>),
    DoubleArray(Vec<f64>),
    Array(ObjectArray),
    Object(Object),
}

impl Reference {
    /// Publishes this `Reference` directly into flat Immix storage synchronously.
    ///
    /// # Errors
    /// Returns an error if managed allocation fails.
    pub(crate) fn into_flat(self, gc: &Arc<GarbageCollector>) -> Result<GcObject> {
        match self {
            Self::Flat(obj) => Ok(obj),
            Self::BooleanArray(v) => {
                GcObject::try_from_primitive_slice(gc, TYPE_ID_BOOLEAN_ARRAY, &v)
            }
            Self::ByteArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_BYTE_ARRAY, &v),
            Self::CharArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_CHAR_ARRAY, &v),
            Self::ShortArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_SHORT_ARRAY, &v),
            Self::IntArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_INT_ARRAY, &v),
            Self::LongArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_LONG_ARRAY, &v),
            Self::FloatArray(v) => GcObject::try_from_primitive_slice(gc, TYPE_ID_FLOAT_ARRAY, &v),
            Self::DoubleArray(v) => {
                GcObject::try_from_primitive_slice(gc, TYPE_ID_DOUBLE_ARRAY, &v)
            }
            Self::Array(arr) => GcObject::try_from_reference_values(gc, &arr.class, &arr.elements),
            Self::Object(obj) => obj.into_flat(gc),
        }
    }

    /// Asynchronously publishes this `Reference` directly into flat Immix storage.
    ///
    /// # Errors
    /// Returns an error if managed allocation fails.
    pub(crate) async fn into_flat_async(self, gc: &Arc<GarbageCollector>) -> Result<GcObject> {
        match self {
            Self::Flat(obj) => Ok(obj),
            Self::BooleanArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_BOOLEAN_ARRAY, &v).await
            }
            Self::ByteArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_BYTE_ARRAY, &v).await
            }
            Self::CharArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_CHAR_ARRAY, &v).await
            }
            Self::ShortArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_SHORT_ARRAY, &v).await
            }
            Self::IntArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_INT_ARRAY, &v).await
            }
            Self::LongArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_LONG_ARRAY, &v).await
            }
            Self::FloatArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_FLOAT_ARRAY, &v).await
            }
            Self::DoubleArray(v) => {
                GcObject::try_from_primitive_slice_async(gc, TYPE_ID_DOUBLE_ARRAY, &v).await
            }
            Self::Array(arr) => {
                GcObject::try_from_reference_values_async(gc, &arr.class, &arr.elements).await
            }
            Self::Object(obj) => obj.into_flat_async(gc).await,
        }
    }

    /// Fallibly creates a new object array reference directly backed by flat Immix storage.
    ///
    /// # Errors
    /// Returns a managed allocation error if the heap cannot satisfy the allocation.
    pub fn try_new_array(
        collector: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        value: Vec<Option<Self>>,
    ) -> Result<Self> {
        let elements: Vec<Value> = value
            .into_iter()
            .map(|opt_ref| Value::try_new_opt_object(collector, opt_ref))
            .collect::<Result<Vec<_>>>()?;
        let flat = GcObject::try_from_reference_values(collector, class, &elements)?;
        Ok(Self::Flat(flat))
    }

    /// Creates a new object array reference directly backed by flat Immix storage.
    ///
    /// Prefer [`Reference::try_new_array`] in fallible runtime paths so OOM propagates cleanly.
    pub fn new_array(
        collector: &Arc<GarbageCollector>,
        class: Arc<Class>,
        value: Vec<Option<Self>>,
    ) -> Self {
        let mut elements = Vec::with_capacity(value.len());
        for opt_ref in value {
            match Value::try_new_opt_object(collector, opt_ref) {
                Ok(val) => elements.push(val),
                Err(_) => elements.push(Value::Object(None)),
            }
        }
        match GcObject::try_from_reference_values(collector, &class, &elements) {
            Ok(flat) => Self::Flat(flat),
            Err(_) => Self::Array(ObjectArray { class, elements }),
        }
    }

    /// Returns the JVM class name of this reference.
    ///
    /// # Errors
    /// Returns an error if a flat descriptor is unavailable.
    pub fn class_name(&self) -> Result<String> {
        match self {
            Self::Flat(obj) => obj.class_name(),
            Self::BooleanArray(_) => Ok("[Z".to_owned()),
            Self::ByteArray(_) => Ok("[B".to_owned()),
            Self::CharArray(_) => Ok("[C".to_owned()),
            Self::ShortArray(_) => Ok("[S".to_owned()),
            Self::IntArray(_) => Ok("[I".to_owned()),
            Self::LongArray(_) => Ok("[J".to_owned()),
            Self::FloatArray(_) => Ok("[F".to_owned()),
            Self::DoubleArray(_) => Ok("[D".to_owned()),
            Self::Array(object_array) => Ok(object_array.class.name().to_owned()),
            Self::Object(object) => Ok(object.class().name().to_owned()),
        }
    }

    /// Returns a slice of `boolean[]` elements.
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

    /// Returns a reference to the object array class and elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an object array.
    pub fn as_class_vec_ref(&self) -> Result<(&Arc<Class>, &[Value])> {
        match self {
            Self::Array(object_array) => Ok((&object_array.class, &object_array.elements)),
            _ => Err(InvalidValueType("Expected array".to_owned())),
        }
    }

    /// Returns a reference to the `Object` payload.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an `Object`.
    pub fn as_object_ref(&self) -> Result<&Object> {
        match self {
            Self::Object(object) => Ok(object),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns a mutable reference to the `Object` payload.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an `Object`.
    pub fn as_object_mut(&mut self) -> Result<&mut Object> {
        match self {
            Self::Object(object) => Ok(object),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }
}

impl Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn fmt_vec<T: Debug>(f: &mut fmt::Formatter<'_>, name: &str, slice: &[T]) -> fmt::Result {
            let mut values = Vec::with_capacity(slice.len());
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
            Self::Flat(obj) => Display::fmt(obj, f),
            Self::BooleanArray(a) => fmt_vec(f, "boolean", a),
            Self::ByteArray(a) => fmt_vec(f, "byte", a),
            Self::CharArray(a) => fmt_vec(f, "char", a),
            Self::ShortArray(a) => fmt_vec(f, "short", a),
            Self::IntArray(a) => fmt_vec(f, "int", a),
            Self::LongArray(a) => fmt_vec(f, "long", a),
            Self::FloatArray(a) => fmt_vec(f, "float", a),
            Self::DoubleArray(a) => fmt_vec(f, "double", a),
            Self::Array(arr) => write!(
                f,
                "{}[{}]",
                arr.class.array_component_type(),
                arr.elements.len()
            ),
            Self::Object(obj) => Display::fmt(obj, f),
        }
    }
}

impl Eq for Reference {}

impl Hash for Reference {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Flat(obj) => {
                if let Ok(r) = obj.as_reference() {
                    r.hash(state);
                }
            }
            Self::BooleanArray(a) => FlatReference::BooleanArray(a).hash(state),
            Self::ByteArray(a) => FlatReference::ByteArray(a).hash(state),
            Self::CharArray(a) => FlatReference::CharArray(a).hash(state),
            Self::ShortArray(a) => FlatReference::ShortArray(a).hash(state),
            Self::IntArray(a) => FlatReference::IntArray(a).hash(state),
            Self::LongArray(a) => FlatReference::LongArray(a).hash(state),
            Self::FloatArray(a) => FlatReference::FloatArray(a).hash(state),
            Self::DoubleArray(a) => FlatReference::DoubleArray(a).hash(state),
            Self::Array(arr) => {
                8u8.hash(state);
                arr.class.name().hash(state);
                arr.elements.hash(state);
            }
            Self::Object(obj) => obj.hash(state),
        }
    }
}

fn flat_eq_staged(flat: &GcObject, staged: &Reference) -> bool {
    let Ok(view) = flat.as_reference() else {
        return false;
    };
    match (view, staged) {
        (FlatReference::BooleanArray(a), Reference::BooleanArray(b))
        | (FlatReference::ByteArray(a), Reference::ByteArray(b)) => a == b.as_slice(),
        (FlatReference::CharArray(a), Reference::CharArray(b)) => a == b.as_slice(),
        (FlatReference::ShortArray(a), Reference::ShortArray(b)) => a == b.as_slice(),
        (FlatReference::IntArray(a), Reference::IntArray(b)) => a == b.as_slice(),
        (FlatReference::LongArray(a), Reference::LongArray(b)) => a == b.as_slice(),
        (FlatReference::FloatArray(a), Reference::FloatArray(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(&x, &y)| x.to_bits() == y.to_bits())
        }
        (FlatReference::DoubleArray(a), Reference::DoubleArray(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(&x, &y)| x.to_bits() == y.to_bits())
        }
        (FlatReference::Array(a), Reference::Array(b)) => {
            a.class.name() == b.class.name() && a.to_vec() == b.elements
        }
        _ => false,
    }
}

impl PartialEq for Reference {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Flat(a), Self::Flat(b)) => {
                Value::Object(Some(a.clone())) == Value::Object(Some(b.clone()))
            }
            (Self::Flat(a), b) => flat_eq_staged(a, b),
            (a, Self::Flat(b)) => flat_eq_staged(b, a),
            (Self::BooleanArray(a), Self::BooleanArray(b))
            | (Self::ByteArray(a), Self::ByteArray(b)) => a == b,
            (Self::CharArray(a), Self::CharArray(b)) => a == b,
            (Self::ShortArray(a), Self::ShortArray(b)) => a == b,
            (Self::IntArray(a), Self::IntArray(b)) => a == b,
            (Self::LongArray(a), Self::LongArray(b)) => a == b,
            (Self::FloatArray(a), Self::FloatArray(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(&x, &y)| x.to_bits() == y.to_bits())
            }
            (Self::DoubleArray(a), Self::DoubleArray(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(&x, &y)| x.to_bits() == y.to_bits())
            }
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl From<GcObject> for Reference {
    fn from(value: GcObject) -> Self {
        Self::Flat(value)
    }
}

impl From<Vec<bool>> for Reference {
    fn from(value: Vec<bool>) -> Self {
        let value: Vec<i8> = value.into_iter().map(i8::from).collect();
        Self::BooleanArray(value)
    }
}

impl From<Vec<i8>> for Reference {
    fn from(value: Vec<i8>) -> Self {
        Self::ByteArray(value)
    }
}

impl From<Vec<u8>> for Reference {
    fn from(value: Vec<u8>) -> Self {
        let value: &[i8] = transmute_ref!(value.as_slice());
        Self::ByteArray(value.to_vec())
    }
}

impl From<Vec<char>> for Reference {
    fn from(value: Vec<char>) -> Self {
        let value: Vec<u16> = value.into_iter().map(|v| v as u16).collect();
        Self::CharArray(value)
    }
}

impl From<Vec<i16>> for Reference {
    fn from(value: Vec<i16>) -> Self {
        Self::ShortArray(value)
    }
}

impl From<Vec<u16>> for Reference {
    fn from(value: Vec<u16>) -> Self {
        let value: &[i16] = transmute_ref!(value.as_slice());
        Self::ShortArray(value.to_vec())
    }
}

impl From<Vec<i32>> for Reference {
    fn from(value: Vec<i32>) -> Self {
        Self::IntArray(value)
    }
}

impl From<Vec<u32>> for Reference {
    fn from(value: Vec<u32>) -> Self {
        let value: &[i32] = transmute_ref!(value.as_slice());
        Self::IntArray(value.to_vec())
    }
}

impl From<Vec<i64>> for Reference {
    fn from(value: Vec<i64>) -> Self {
        Self::LongArray(value)
    }
}

impl From<Vec<u64>> for Reference {
    fn from(value: Vec<u64>) -> Self {
        let value: &[i64] = transmute_ref!(value.as_slice());
        Self::LongArray(value.to_vec())
    }
}

impl From<Vec<isize>> for Reference {
    fn from(value: Vec<isize>) -> Self {
        let value: Vec<i64> = value.into_iter().map(|v| v as i64).collect();
        Self::LongArray(value)
    }
}

impl From<Vec<usize>> for Reference {
    fn from(value: Vec<usize>) -> Self {
        #[expect(clippy::cast_possible_wrap)]
        let value: Vec<i64> = value.into_iter().map(|v| v as i64).collect();
        Self::LongArray(value)
    }
}

impl From<Vec<f32>> for Reference {
    fn from(value: Vec<f32>) -> Self {
        Self::FloatArray(value)
    }
}

impl From<Vec<f64>> for Reference {
    fn from(value: Vec<f64>) -> Self {
        Self::DoubleArray(value)
    }
}

impl TryFrom<(Arc<Class>, Vec<Value>)> for Reference {
    type Error = crate::Error;

    fn try_from((class, elements): (Arc<Class>, Vec<Value>)) -> Result<Self> {
        for value in &elements {
            if !matches!(value, Value::Object(_)) {
                return Err(InvalidValueType("Expected object".to_owned()));
            }
        }
        Ok(Self::Array(ObjectArray { class, elements }))
    }
}

impl From<Object> for Reference {
    fn from(value: Object) -> Self {
        Self::Object(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::DefaultHasher;

    fn hash(value: &Reference) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    #[tokio::test]
    async fn publishing_primitive_arrays_preserves_type_contents_and_hash() -> Result<()> {
        let gc = GarbageCollector::new();
        let cases = [
            (Reference::from(vec![true, false]), "[Z", "boolean[1, 0]"),
            (Reference::from(vec![255u8]), "[B", "byte[-1]"),
            (Reference::from(vec!['é']), "[C", "char[233]"),
            (Reference::from(vec![65535u16]), "[S", "short[-1]"),
            (Reference::from(vec![u32::MAX]), "[I", "int[-1]"),
            (Reference::from(vec![u64::MAX]), "[J", "long[-1]"),
            (
                Reference::from(vec![-0.0f32, f32::NAN]),
                "[F",
                "float[-0.0, NaN]",
            ),
            (
                Reference::from(vec![f64::NAN, 0.0]),
                "[D",
                "double[NaN, 0.0]",
            ),
        ];
        for (input, descriptor, formatted) in cases {
            let staged = input.clone();
            let sync = Reference::from(input.clone().into_flat(&gc)?);
            let asynchronous = Reference::from(input.into_flat_async(&gc).await?);
            for value in [&staged, &sync, &asynchronous] {
                assert_eq!(value.class_name()?, descriptor);
                assert_eq!(value.to_string(), formatted);
                assert_eq!(value, &staged);
                assert_eq!(&staged, value);
                assert_eq!(hash(value), hash(&staged));
            }
        }
        Ok(())
    }

    #[test]
    fn ordered_primitive_array_updates_return_the_observed_value() -> Result<()> {
        use std::sync::atomic::Ordering;

        let gc = GarbageCollector::new();
        let cases = [
            (Reference::from(vec![false]), Value::Int(0), Value::Int(1)),
            (Reference::from(vec![-1i8]), Value::Int(-1), Value::Int(127)),
            (
                Reference::from(vec!['é']),
                Value::Int(233),
                Value::Int(0xffff),
            ),
            (
                Reference::from(vec![-300i16]),
                Value::Int(-300),
                Value::Int(32767),
            ),
            (
                Reference::from(vec![42i32]),
                Value::Int(42),
                Value::Int(i32::MIN),
            ),
            (
                Reference::from(vec![19i64]),
                Value::Long(19),
                Value::Long(i64::MAX),
            ),
            (
                Reference::from(vec![1.5f32]),
                Value::Float(1.5),
                Value::Float(-2.0),
            ),
            (
                Reference::from(vec![-4.25f64]),
                Value::Double(-4.25),
                Value::Double(2.5),
            ),
        ];
        for (array, old, new) in cases {
            let array = array.into_flat(&gc)?;
            assert_eq!(array.array_get_ordered(0, Ordering::Acquire)?, old);
            for mismatch in [&Value::Object(None), &new] {
                assert_eq!(
                    array.array_compare_exchange(0, mismatch, new.clone())?,
                    (old.clone(), false)
                );
            }
            assert_eq!(
                array.array_compare_exchange(0, &old, new.clone())?,
                (old.clone(), true)
            );
            assert_eq!(array.array_get_ordered(0, Ordering::Acquire)?, new);
            array.array_set_ordered(0, old.clone(), Ordering::Release)?;
            assert_eq!(array.array_get_ordered(0, Ordering::Acquire)?, old);
            assert!(array.array_compare_exchange(1, &old, new.clone()).is_err());
            assert!(array.array_set_ordered(1, new, Ordering::Release).is_err());
            assert!(array.array_get_ordered(1, Ordering::Acquire).is_err());
        }
        Ok(())
    }

    #[test]
    fn bytewise_compare_exchange_handles_unaligned_and_trailing_bytes() -> Result<()> {
        let gc = GarbageCollector::new();
        let array = Reference::from(vec![1i8, 2, 3, 4, 5]).into_flat(&gc)?;
        assert_eq!(
            array.compare_exchange_bytes(1, [2, 3], [8, 9])?,
            Some([2, 3])
        );
        assert_eq!(
            array.compare_exchange_bytes(1, [2, 3], [7, 7])?,
            Some([8, 9])
        );
        assert_eq!(
            array.compare_exchange_bytes(4, [5, 0, 0, 0], [6, 6, 6, 6])?,
            Some([5, 0, 0, 0])
        );
        assert_eq!(
            array.compare_exchange_bytes(0, [1, 8, 9, 4], [4, 3, 2, 1])?,
            Some([1, 8, 9, 4])
        );
        assert!(array.compare_exchange_bytes(5, [0], [1]).is_err());
        assert_eq!(array.as_reference()?.as_byte_vec_ref()?, &[4, 3, 2, 1, 6]);
        Ok(())
    }

    #[test]
    fn primitive_array_accessors_check_java_component_types() -> Result<()> {
        let values = [
            Reference::from(vec![true]),
            Reference::from(vec![-1i8]),
            Reference::from(vec!['x']),
            Reference::from(vec![-2i16]),
            Reference::from(vec![3i32]),
            Reference::from(vec![-4i64]),
            Reference::from(vec![5.0f32]),
            Reference::from(vec![6.0f64]),
        ];
        for (i, value) in values.iter().enumerate() {
            let matches = [
                value.as_bool_vec_ref().is_ok(),
                value.as_byte_vec_ref().is_ok(),
                value.as_char_vec_ref().is_ok(),
                value.as_short_vec_ref().is_ok(),
                value.as_int_vec_ref().is_ok(),
                value.as_long_vec_ref().is_ok(),
                value.as_float_vec_ref().is_ok(),
                value.as_double_vec_ref().is_ok(),
            ];
            for (j, matched) in matches.into_iter().enumerate() {
                assert_eq!(matched, i == j);
            }
            assert!(value.as_class_vec_ref().is_err());
            assert!(value.as_object_ref().is_err());
        }
        assert_eq!(values[0].as_bool_vec_ref()?, &[1]);
        assert_eq!(values[1].as_byte_vec_ref()?, &[-1]);
        assert_eq!(values[2].as_char_vec_ref()?, &[120]);
        assert_eq!(values[3].as_short_vec_ref()?, &[-2]);
        assert_eq!(values[4].as_int_vec_ref()?, &[3]);
        assert_eq!(values[5].as_long_vec_ref()?, &[-4]);
        assert_eq!(values[6].as_float_vec_ref()?, &[5.0]);
        assert_eq!(values[7].as_double_vec_ref()?, &[6.0]);
        Ok(())
    }

    #[test]
    fn test_try_new_array_and_new_array() -> Result<()> {
        let gc = GarbageCollector::new();
        let mut cp = ristretto_classfile::ConstantPool::new();
        let this_class = cp.add_class("[Ljava/lang/Object;")?;
        let arr_class = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: cp,
                this_class,
                ..Default::default()
            },
        )?;
        let elem = Reference::from(vec![1i32, 2i32]);
        let flat = Reference::try_new_array(&gc, &arr_class, vec![Some(elem.clone()), None])?;
        assert_eq!(flat.class_name()?, "[Ljava/lang/Object;");
        let fallback = Reference::new_array(&gc, arr_class, vec![Some(elem), None]);
        assert_eq!(fallback.class_name()?, "[Ljava/lang/Object;");
        gc.stop()?;
        Ok(())
    }

    #[test]
    fn test_reference_variants_display_hash_equality_and_conversions() -> Result<()> {
        use std::collections::hash_map::DefaultHasher;

        let gc = GarbageCollector::new();
        let mut cp = ristretto_classfile::ConstantPool::new();
        let obj_idx = cp.add_class("RefTestObj")?;
        let obj_cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                constant_pool: cp,
                this_class: obj_idx,
                ..Default::default()
            },
        )?;
        obj_cls.finalize_field_layout()?;
        let mut rcp = ristretto_classfile::ConstantPool::new();
        let arr_idx = rcp.add_class("[LRefTestObj;")?;
        let arr_cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: rcp,
                this_class: arr_idx,
                ..Default::default()
            },
        )?;

        // From<Vec<isize>> and From<Vec<usize>>.
        assert_eq!(
            Reference::from(vec![-1isize, 2]).as_long_vec_ref()?,
            &[-1, 2]
        );
        assert_eq!(Reference::from(vec![3usize, 4]).as_long_vec_ref()?, &[3, 4]);

        // Reference::Array and Reference::Object class_name, accessors, Display, Hash, PartialEq.
        let mut obj_ref = Reference::Object(Object::new(obj_cls)?);
        assert_eq!(obj_ref.class_name()?, "RefTestObj");
        assert!(obj_ref.as_object_ref().is_ok());
        assert!(obj_ref.as_object_mut().is_ok());
        assert!(format!("{obj_ref}").contains("RefTestObj"));
        let mut int_ref = Reference::from(vec![1i32; 40]);
        assert!(int_ref.as_object_mut().is_err());
        assert!(format!("{int_ref}").starts_with("int["));

        let arr_ref = Reference::try_from((arr_cls.clone(), vec![Value::Object(None)]))?;
        let arr_ref2 = Reference::try_from((arr_cls.clone(), vec![Value::Object(None)]))?;
        assert_eq!(arr_ref.class_name()?, "[LRefTestObj;");
        assert!(arr_ref.as_class_vec_ref().is_ok());
        assert!(format!("{arr_ref}").contains("[1]"));
        assert_eq!(arr_ref, arr_ref2);
        assert_eq!(obj_ref, obj_ref.clone());
        assert_ne!(arr_ref, obj_ref);

        // Non-object element rejected by TryFrom<(Arc<Class>, Vec<Value>)>.
        assert!(Reference::try_from((arr_cls.clone(), vec![Value::Int(1)])).is_err());

        // Flat vs Flat, Flat vs Array, and Hash across Flat/Array/Object.
        let flat_arr = Reference::Flat(GcObject::try_new_reference_array(&gc, &arr_cls, 1)?);
        let flat_arr2 = Reference::Flat(GcObject::try_new_reference_array(&gc, &arr_cls, 1)?);
        assert_eq!(flat_arr, flat_arr2);
        assert_eq!(flat_arr, arr_ref);
        assert_ne!(flat_arr, obj_ref);

        let mut h = DefaultHasher::new();
        flat_arr.hash(&mut h);
        arr_ref.hash(&mut h);
        obj_ref.hash(&mut h);

        // try_new_array & new_array + flat_eq_staged across all 8 primitive array types.
        let try_arr =
            Reference::try_new_array(&gc, &arr_cls, vec![None, Some(Reference::from(vec![1i32]))])?;
        assert_eq!(try_arr.class_name()?, "[LRefTestObj;");
        let new_arr = Reference::new_array(&gc, arr_cls, vec![None]);
        assert_eq!(new_arr.class_name()?, "[LRefTestObj;");

        for staged in [
            Reference::from(vec![true, false]),
            Reference::from(vec![1i8, 2]),
            Reference::from(vec!['a', 'b']),
            Reference::from(vec![3i16, 4]),
            Reference::from(vec![5i32, 6]),
            Reference::from(vec![7i64, 8]),
            Reference::from(vec![1.5f32, 2.5]),
            Reference::from(vec![3.5f64, 4.5]),
        ] {
            let flat_val = Value::try_new_object(&gc, staged.clone())?;
            if let Value::Object(Some(flat_obj)) = flat_val {
                assert_eq!(Reference::Flat(flat_obj), staged);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_reference_into_flat_async_all_variants() -> Result<()> {
        let gc = GarbageCollector::new();
        let mut cp = ristretto_classfile::ConstantPool::new();
        let obj_idx = cp.add_class("AsyncRefObj")?;
        let obj_cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                constant_pool: cp,
                this_class: obj_idx,
                ..Default::default()
            },
        )?;
        obj_cls.finalize_field_layout()?;
        let mut rcp = ristretto_classfile::ConstantPool::new();
        let arr_idx = rcp.add_class("[LAsyncRefObj;")?;
        let arr_cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: rcp,
                this_class: arr_idx,
                ..Default::default()
            },
        )?;

        let existing =
            GcObject::try_new_primitive_array(&gc, &ristretto_classfile::BaseType::Byte, 2)?;
        for r in [
            Reference::Flat(existing),
            Reference::from(vec![true]),
            Reference::from(vec![1i8]),
            Reference::from(vec!['x']),
            Reference::from(vec![2i16]),
            Reference::from(vec![3i32]),
            Reference::from(vec![4i64]),
            Reference::from(vec![1.0f32]),
            Reference::from(vec![2.0f64]),
            Reference::try_from((arr_cls, vec![Value::Object(None)]))?,
            Reference::Object(Object::new(obj_cls)?),
        ] {
            let flat = r.into_flat_async(&gc).await?;
            assert_ne!(flat.class_name()?, "");
        }
        Ok(())
    }
}
